use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use futures_util::stream;
use serde_json::{Value, json};

use crate::http::{collect_body, upstream_client};
use crate::protocol::{
    Endpoint, UpstreamApiError, apply_free_request_shape, build_upstream_headers,
    classify_upstream_429, error_to_exception, retry_after_from_headers, truthy,
};
use crate::state::AppState;
use crate::stream::{CollectError, SseReader, collect_anthropic, collect_chat, collect_responses};

pub fn json_response(
    status: u16,
    value: &Value,
    extra_headers: Vec<(&'static str, String)>,
) -> Response {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    let mut builder = Response::builder()
        .status(StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY))
        .header("content-type", "application/json");
    for (name, value) in extra_headers {
        builder = builder.header(name, value);
    }
    builder
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn detail_error(status: u16, message: &str) -> Response {
    json_response(status, &json!({"detail": message}), vec![])
}

pub fn upstream_error_response(error: &UpstreamApiError) -> Response {
    let (status, error_type) = match error.kind.as_str() {
        "free_tier" => (403u16, "free_tier_restricted"),
        "free_usage_limit" => (429, "free_usage_limit"),
        "rate_limit" => (429, "rate_limit"),
        _ => (error.status_code, "upstream_error"),
    };
    let mut headers = vec![("x-upstream-error", error.kind.clone())];
    if let Some(retry_after) = error.retry_after {
        headers.push(("retry-after", retry_after.to_string()));
    }
    json_response(
        status,
        &json!({
            "error": {
                "message": error.message,
                "type": error_type,
                "code": status
            }
        }),
        headers,
    )
}

pub struct FlowGuard {
    state: Arc<AppState>,
    lease_id: String,
    counted_stream: bool,
}

impl FlowGuard {
    fn new(state: Arc<AppState>, lease_id: String) -> Self {
        Self {
            state,
            lease_id,
            counted_stream: false,
        }
    }

    fn mark_stream(&mut self) {
        self.state
            .metrics
            .active_flows
            .fetch_add(1, Ordering::SeqCst);
        self.counted_stream = true;
    }
}

impl Drop for FlowGuard {
    fn drop(&mut self) {
        if self.counted_stream {
            self.state
                .metrics
                .active_flows
                .fetch_sub(1, Ordering::SeqCst);
        }
        let state = self.state.clone();
        let lease_id = std::mem::take(&mut self.lease_id);
        if lease_id.is_empty() {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(move || {
                state.db.release_flow_lease(&lease_id);
            });
        } else {
            state.db.release_flow_lease(&lease_id);
        }
    }
}

struct StreamState {
    reader: SseReader,
    pending: Option<Vec<u8>>,
    guard: FlowGuard,
    last_renewal: Instant,
    last_usage_total: i64,
}

fn observe_stream_line(state: &Arc<AppState>, line: &[u8], last_total: &mut i64) {
    if !line.starts_with(b"data:") {
        return;
    }
    let Some(payload) = crate::stream::parse_sse_line(line) else {
        return;
    };
    let usage = payload
        .get("usage")
        .or_else(|| payload.get("response").and_then(|r| r.get("usage")));
    let Some(usage) = usage else {
        return;
    };
    let prompt = usage
        .get("prompt_tokens")
        .or_else(|| usage.get("input_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let completion = usage
        .get("completion_tokens")
        .or_else(|| usage.get("output_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let total = prompt + completion;
    if total <= 0 || total <= *last_total {
        return;
    }
    let delta = total - (*last_total).max(0);
    let first = *last_total == 0;
    *last_total = total;
    let model = payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    if first {
        state.db.record_usage(model, prompt, completion, 0.0);
    } else {
        state.db.record_usage(model, 0, delta, 0.0);
    }
    state.record_usage_tokens(delta as u64);
}

fn sse_passthrough_stream(
    state: StreamState,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static {
    stream::unfold(state, |mut st| async move {
        let line = if let Some(first) = st.pending.take() {
            Some(first)
        } else {
            match st.reader.next_line().await {
                Ok(line) => line,
                Err(err) => {
                    log::debug!("Upstream stream ended with error: {err}");
                    None
                }
            }
        };
        match line {
            Some(line) if !line.is_empty() => {
                let state_for_usage = st.guard.state.clone();
                observe_stream_line(&state_for_usage, &line, &mut st.last_usage_total);
                if st.last_renewal.elapsed() >= Duration::from_secs(30) {
                    st.guard.state.db.acquire_flow_lease(
                        &st.guard.lease_id,
                        st.guard.state.cfg.stream_timeout + 60,
                    );
                    st.last_renewal = Instant::now();
                }
                let mut out = line;
                out.extend_from_slice(b"\n\n");
                Some((Ok::<Bytes, std::io::Error>(Bytes::from(out)), st))
            }
            Some(_) => Some((Ok(Bytes::from_static(b"\n")), st)),
            None => None,
        }
    })
}

fn target_url(state: &AppState, endpoint: Endpoint) -> String {
    match endpoint {
        Endpoint::Chat => state.cfg.chat_url(),
        Endpoint::Messages => state.cfg.anthropic_url.clone(),
        Endpoint::Responses => state.cfg.responses_url(),
    }
}

pub async fn forward(
    state: Arc<AppState>,
    endpoint: Endpoint,
    client_headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut payload: Value = match serde_json::from_slice::<Value>(&body) {
        Ok(value) if value.is_object() => value,
        Ok(_) => return detail_error(400, "Request body must be a JSON object"),
        Err(_) => return detail_error(400, "Request body must contain valid JSON"),
    };

    let client_wants_stream = truthy(payload.get("stream"));

    let raw_model = payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let discovered = state.discovered_model_ids();
    let model_name =
        if raw_model.is_empty() || (!discovered.is_empty() && !discovered.contains(&raw_model)) {
            state.get_default_model()
        } else {
            raw_model
        };
    payload["model"] = Value::String(model_name.clone());
    apply_free_request_shape(&mut payload, endpoint, &model_name, &state.cfg);

    state.metrics.total_requests.fetch_add(1, Ordering::Relaxed);
    state
        .usage
        .requests_since_rotation
        .fetch_add(1, Ordering::Relaxed);
    let _ = endpoint.label();

    let mut headers = build_upstream_headers(&client_headers, endpoint, &state.cfg);
    let url = target_url(&state, endpoint);
    let request_body = serde_json::to_vec(&payload).unwrap_or_else(|_| b"{}".to_vec());

    let mut rotation_attempts: u32 = 0;
    let mut attempted_version_bump = false;

    let (response, _proxy_used) = loop {
        let proxy = state.next_outbound_proxy().await;
        if proxy.is_none() && state.cfg.require_outbound_proxy {
            state
                .metrics
                .failed_requests
                .fetch_add(1, Ordering::Relaxed);
            return json_response(
                502,
                &json!({"error": {
                    "message": "No outbound proxy available (REQUIRE_OUTBOUND_PROXY=1).",
                    "type": "no_outbound_proxy",
                    "code": 502
                }}),
                vec![],
            );
        }

        let prefer_ipv6 = state.cfg.warp_force_ipv6
            && proxy.as_deref() == Some(state.cfg.warp_proxy_url.as_str());
        let client = upstream_client(proxy.as_deref(), prefer_ipv6);
        let mut request = match hyper::Request::builder()
            .method(hyper::Method::POST)
            .uri(&url)
            .body(http_body_util::Full::new(Bytes::from(request_body.clone())))
        {
            Ok(request) => request,
            Err(err) => {
                state
                    .metrics
                    .failed_requests
                    .fetch_add(1, Ordering::Relaxed);
                log::error!("Failed building upstream request for {url}: {err}");
                return json_response(
                    502,
                    &json!({"error": {
                        "message": "Failed connecting to upstream.",
                        "type": "upstream_connect_error",
                        "code": 502
                    }}),
                    vec![],
                );
            }
        };
        *request.headers_mut() = headers.clone();

        let response = match tokio::time::timeout(
            Duration::from_secs(state.cfg.stream_timeout),
            client.request(request),
        )
        .await
        {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => {
                state
                    .metrics
                    .failed_requests
                    .fetch_add(1, Ordering::Relaxed);
                log::error!("Failed connecting to upstream {url}: {err}");
                return json_response(
                    502,
                    &json!({"error": {
                        "message": "Failed connecting to upstream.",
                        "type": "upstream_connect_error",
                        "code": 502
                    }}),
                    vec![],
                );
            }
            Err(_) => {
                state
                    .metrics
                    .failed_requests
                    .fetch_add(1, Ordering::Relaxed);
                log::error!("Timed out connecting to upstream {url}");
                return json_response(
                    502,
                    &json!({"error": {
                        "message": "Failed connecting to upstream.",
                        "type": "upstream_connect_error",
                        "code": 502
                    }}),
                    vec![],
                );
            }
        };

        let status = response.status().as_u16();

        if status == 426 && !attempted_version_bump {
            attempted_version_bump = true;
            drop(response);
            let bumped = state.cfg.bumped_user_agent();
            if let Ok(value) = HeaderValue::from_str(&bumped) {
                headers.insert(axum::http::header::USER_AGENT, value);
            }
            log::warn!("Upstream 426 (upgrade required); retrying once with {bumped}");
            continue;
        }

        if status == 429 {
            let retry_seconds = retry_after_from_headers(response.headers());
            let raw_body = collect_body(response).await;
            let err_payload: Value = serde_json::from_slice(&raw_body).unwrap_or_else(|_| {
                json!({"error": {
                    "type": "upstream_error",
                    "message": String::from_utf8_lossy(&raw_body).to_string()
                }})
            });
            let (category, retry_seconds) = classify_upstream_429(&err_payload, retry_seconds);
            if category == "quota" && rotation_attempts == 0 {
                state.note_quota_hit(retry_seconds);
            }

            if rotation_attempts >= state.cfg.rotate_max_attempts || !state.cfg.rotate_on_429 {
                state
                    .metrics
                    .rate_limited_requests
                    .fetch_add(1, Ordering::Relaxed);
                let mut resp_headers = vec![("x-rate-limit-reason", category)];
                if let Some(seconds) = retry_seconds {
                    resp_headers.push(("retry-after", seconds.to_string()));
                }
                return json_response(429, &err_payload, resp_headers);
            }

            rotation_attempts += 1;
            log::warn!(
                "Upstream 429 ({category}) for model '{model_name}'; triggering IP rotation (attempt {rotation_attempts}/{}) and retrying.",
                state.cfg.rotate_max_attempts
            );
            let rotated = state
                .rotator
                .trigger_rotation_on_429(rotation_attempts > 1)
                .await;
            if !rotated && state.proxy_pool.len() <= 1 {
                log::warn!(
                    "IP rotation not confirmed and no alternate proxy; returning 429 without retry."
                );
                state
                    .metrics
                    .rate_limited_requests
                    .fetch_add(1, Ordering::Relaxed);
                let mut resp_headers = vec![("x-rate-limit-reason", category)];
                if let Some(seconds) = retry_seconds {
                    resp_headers.push(("retry-after", seconds.to_string()));
                }
                return json_response(429, &err_payload, resp_headers);
            }
            continue;
        }

        if status >= 400 {
            let retry_seconds = retry_after_from_headers(response.headers());
            let raw_body = collect_body(response).await;
            let mut payload_value: Value = serde_json::from_slice(&raw_body).unwrap_or_else(|_| {
                json!({"error": {
                    "message": format!("Upstream returned HTTP {status}."),
                    "type": "upstream_error",
                    "code": status
                }})
            });
            if !payload_value.is_object() {
                payload_value = json!({"error": {
                    "message": format!("Upstream returned HTTP {status}."),
                    "type": "upstream_error",
                    "code": status
                }});
            }
            state
                .metrics
                .failed_requests
                .fetch_add(1, Ordering::Relaxed);
            if let Some(err) = error_to_exception(&payload_value, retry_seconds) {
                log::warn!(
                    "Upstream error for model '{model_name}': kind={} status={status} message={}",
                    err.kind,
                    err.message
                );
                if err.kind == "upstream_error" {
                    return json_response(status, &payload_value, vec![]);
                }
                return upstream_error_response(&err);
            }
            return json_response(status, &payload_value, vec![]);
        }

        break (response, proxy);
    };

    state
        .metrics
        .successful_requests
        .fetch_add(1, Ordering::Relaxed);

    let lease_id: String = {
        let mut bytes = [0u8; 16];
        rand::RngCore::fill_bytes(&mut rand::rng(), &mut bytes);
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    };
    if !state
        .db
        .acquire_flow_lease(&lease_id, state.cfg.stream_timeout + 60)
    {
        log::warn!("Could not acquire flow lease {lease_id}; stream proceeds unprotected.");
    }
    let mut guard = FlowGuard::new(state.clone(), lease_id);
    let retry_after = retry_after_from_headers(response.headers());
    let mut reader = SseReader::new(
        response,
        Some(Duration::from_secs(state.cfg.stream_timeout)),
    );

    if client_wants_stream {
        let first_line = loop {
            match reader.next_line().await {
                Ok(Some(line)) if line.is_empty() => continue,
                Ok(Some(line)) => break Some(line),
                Ok(None) => break None,
                Err(err) => {
                    log::error!("Upstream stream error: {err}");
                    return json_response(
                        502,
                        &json!({"error": {"message": "Stream error from upstream.", "code": 502}}),
                        vec![],
                    );
                }
            }
        };
        let Some(first_line) = first_line else {
            return json_response(
                502,
                &json!({"error": {"message": "Empty response from upstream.", "code": 502}}),
                vec![],
            );
        };

        let raw_text = String::from_utf8_lossy(&first_line).trim().to_string();
        if raw_text.starts_with('{')
            && (raw_text.contains("FreeUsageLimitError") || raw_text.contains("error"))
            && let Ok(err_json) = serde_json::from_str::<Value>(&raw_text)
        {
            if err_json.get("error").is_some()
                && let Some(err) = error_to_exception(&err_json, retry_after)
            {
                return upstream_error_response(&err);
            }
            log::debug!(
                "First stream chunk looks like an error but did not classify; passing through."
            );
        }

        guard.mark_stream();
        let stream_state = StreamState {
            reader,
            pending: Some(first_line),
            guard,
            last_renewal: Instant::now(),
            last_usage_total: 0,
        };
        let body = Body::from_stream(sse_passthrough_stream(stream_state));
        return Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "text/event-stream")
            .header("cache-control", "no-cache")
            .header("x-accel-buffering", "no")
            .header("connection", "keep-alive")
            .body(body)
            .unwrap_or_else(|_| Response::new(Body::empty()));
    }

    let result = match endpoint {
        Endpoint::Chat => collect_chat(&mut reader, retry_after, &model_name).await,
        Endpoint::Messages => collect_anthropic(&mut reader, retry_after, &model_name).await,
        Endpoint::Responses => collect_responses(&mut reader, retry_after, &model_name).await,
    };

    let assembled = match result {
        Ok(value) => value,
        Err(CollectError::Api(err)) => return upstream_error_response(&err),
        Err(CollectError::Stream(err)) => {
            log::error!("Failed assembling response for {model_name}: {err}");
            return json_response(
                502,
                &json!({"error": {"message": "Failed assembling response.", "code": 502}}),
                vec![],
            );
        }
    };

    let usage = assembled.get("usage").cloned().unwrap_or(json!({}));
    let prompt_tokens = usage
        .get("prompt_tokens")
        .or_else(|| usage.get("input_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let completion_tokens = usage
        .get("completion_tokens")
        .or_else(|| usage.get("output_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    state
        .db
        .record_usage(&model_name, prompt_tokens, completion_tokens, 0.0);
    state.record_usage_tokens((prompt_tokens + completion_tokens).max(0) as u64);

    drop(guard);
    json_response(200, &assembled, vec![])
}
