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
    let mut warp_fallback_attempted = false;
    let connect_timeout = Duration::from_secs(state.cfg.upstream_connect_timeout.max(1));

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

        let proxy_is_warp = proxy.as_deref() == Some(state.cfg.warp_proxy_url.as_str());
        let prefer_ipv6 = state.cfg.warp_force_ipv6 && proxy_is_warp;
        let client = upstream_client(proxy.as_deref(), prefer_ipv6, connect_timeout);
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
            Ok(Ok(resp)) => {
                if proxy_is_warp {
                    state.proxy_pool.mark_warp_healthy();
                }
                resp
            }
            Ok(Err(err)) => {
                if proxy_is_warp && !warp_fallback_attempted && !state.cfg.require_outbound_proxy {
                    state.proxy_pool.mark_warp_failed();
                    warp_fallback_attempted = true;
                    log::warn!(
                        "WARP SOCKS connection failed for {url}: {err}; marking WARP unhealthy for {}s and retrying via direct host IP.",
                        state.cfg.warp_failure_cooldown.max(1)
                    );
                    continue;
                }
                if proxy_is_warp {
                    state.proxy_pool.mark_warp_failed();
                }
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
                if proxy_is_warp && !warp_fallback_attempted && !state.cfg.require_outbound_proxy {
                    state.proxy_pool.mark_warp_failed();
                    warp_fallback_attempted = true;
                    log::warn!(
                        "WARP SOCKS connection timed out for {url}; marking WARP unhealthy for {}s and retrying via direct host IP.",
                        state.cfg.warp_failure_cooldown.max(1)
                    );
                    continue;
                }
                if proxy_is_warp {
                    state.proxy_pool.mark_warp_failed();
                }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, AtomicUsize};

    use axum::body::to_bytes;
    use axum::http::HeaderMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    use crate::config::Config;
    use crate::protocol::Endpoint;
    use crate::state::AppState;

    static NEXT_DB: AtomicU64 = AtomicU64::new(0);

    fn test_state(configure: impl FnOnce(&mut Config)) -> Arc<AppState> {
        let mut cfg = Config::from_env();
        let n = NEXT_DB.fetch_add(1, Ordering::Relaxed);
        cfg.metrics_db_path = std::env::temp_dir().join(format!(
            "opencode-ip-rotator-upstream-{}-{}.db",
            std::process::id(),
            n
        ));
        cfg.proxy_list_file = cfg.metrics_db_path.with_extension("proxies.txt");
        cfg.proxy_list_env.clear();
        cfg.custom_outbound_proxy.clear();
        cfg.require_outbound_proxy = false;
        cfg.warp_autoconnect = false;
        cfg.warp_force_ipv6 = false;
        cfg.warp_failure_cooldown = 60;
        cfg.warp_probe_timeout = 1;
        cfg.upstream_connect_timeout = 1;
        cfg.stream_timeout = 5;
        cfg.rotate_on_429 = false;
        cfg.default_model = "big-pickle".to_string();
        cfg.default_model_override = String::new();
        configure(&mut cfg);
        let state = Arc::new(AppState::new(cfg));
        state.db.init();
        state
    }

    async fn spawn_mock_upstream(hits: Arc<AtomicUsize>) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind upstream");
        let port = listener.local_addr().expect("upstream addr").port();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let hits = hits.clone();
                tokio::spawn(async move {
                    if read_http_request(&mut stream).await {
                        hits.fetch_add(1, Ordering::SeqCst);
                    }
                    let body = concat!(
                        "data: {\"id\":\"chatcmpl-test\",\"object\":\"chat.completion.chunk\",",
                        "\"model\":\"big-pickle\",\"choices\":[{\"index\":0,",
                        "\"delta\":{\"content\":\"OK\"},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: [DONE]\n\n"
                    );
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        port
    }

    async fn read_http_request(stream: &mut TcpStream) -> bool {
        let mut total = Vec::new();
        let mut buf = [0u8; 4096];
        let header_end = loop {
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => return false,
                Ok(n) => {
                    total.extend_from_slice(&buf[..n]);
                    if let Some(pos) = total.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                }
            }
        };
        let headers = String::from_utf8_lossy(&total[..header_end]).to_ascii_lowercase();
        let content_length = headers
            .lines()
            .find_map(|line| {
                line.strip_prefix("content-length:")
                    .and_then(|v| v.trim().parse::<usize>().ok())
            })
            .unwrap_or(0);
        while total.len() < header_end + content_length {
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => return false,
                Ok(n) => total.extend_from_slice(&buf[..n]),
            }
        }
        true
    }

    async fn spawn_dead_socks() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind dead socks");
        let port = listener.local_addr().expect("dead socks addr").port();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 256];
                    loop {
                        match stream.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                    }
                });
            }
        });
        port
    }

    async fn spawn_forwarding_socks(connects: Arc<AtomicUsize>) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind socks");
        let port = listener.local_addr().expect("socks addr").port();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let connects = connects.clone();
                tokio::spawn(async move {
                    if handle_socks_client(&mut stream, &connects).await.is_err() {
                        log::debug!("mock SOCKS connection ended with error");
                    }
                });
            }
        });
        port
    }

    async fn handle_socks_client(
        stream: &mut TcpStream,
        connects: &AtomicUsize,
    ) -> std::io::Result<()> {
        let mut head = [0u8; 2];
        stream.read_exact(&mut head).await?;
        if head[0] != 5 {
            return Err(std::io::Error::other("unsupported SOCKS version"));
        }
        let mut methods = vec![0u8; head[1] as usize];
        stream.read_exact(&mut methods).await?;
        stream.write_all(&[5, 0]).await?;

        let mut req = [0u8; 4];
        stream.read_exact(&mut req).await?;
        if req[0] != 5 || req[1] != 1 {
            return Err(std::io::Error::other("unsupported SOCKS request"));
        }
        let host = match req[3] {
            1 => {
                let mut addr = [0u8; 4];
                stream.read_exact(&mut addr).await?;
                format!("{}.{}.{}.{}", addr[0], addr[1], addr[2], addr[3])
            }
            3 => {
                let mut len = [0u8; 1];
                stream.read_exact(&mut len).await?;
                let mut domain = vec![0u8; len[0] as usize];
                stream.read_exact(&mut domain).await?;
                String::from_utf8_lossy(&domain).into_owned()
            }
            4 => {
                let mut addr = [0u8; 16];
                stream.read_exact(&mut addr).await?;
                std::net::Ipv6Addr::from(addr).to_string()
            }
            _ => return Err(std::io::Error::other("unsupported SOCKS address type")),
        };
        let mut port = [0u8; 2];
        stream.read_exact(&mut port).await?;
        let port = u16::from_be_bytes(port);

        let mut upstream = TcpStream::connect((host.as_str(), port)).await?;
        stream.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        connects.fetch_add(1, Ordering::SeqCst);
        tokio::io::copy_bidirectional(stream, &mut upstream).await?;
        Ok(())
    }

    fn chat_request() -> Bytes {
        Bytes::from_static(
            br#"{"model":"big-pickle","messages":[{"role":"user","content":"Reply OK"}]}"#,
        )
    }

    async fn assert_ok_response(response: Response) {
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read response body");
        let value: Value = serde_json::from_slice(&bytes).expect("response JSON");
        assert_eq!(value["choices"][0]["message"]["content"], "OK");
    }

    #[tokio::test]
    async fn dead_warp_socks_falls_back_to_direct_and_cools_down() {
        let upstream_hits = Arc::new(AtomicUsize::new(0));
        let upstream_port = spawn_mock_upstream(upstream_hits.clone()).await;
        let dead_socks_port = spawn_dead_socks().await;
        let state = test_state(|cfg| {
            cfg.zen_target_base = format!("http://127.0.0.1:{upstream_port}/v1");
            cfg.warp_proxy_url = format!("socks5h://127.0.0.1:{dead_socks_port}");
        });

        let response = forward(
            state.clone(),
            Endpoint::Chat,
            HeaderMap::new(),
            chat_request(),
        )
        .await;

        assert_ok_response(response).await;
        assert_eq!(upstream_hits.load(Ordering::SeqCst), 1);
        assert!(state.proxy_pool.warp_in_cooldown());
        assert!(state.next_outbound_proxy().await.is_none());
    }

    #[tokio::test]
    async fn healthy_warp_socks_is_used_for_upstream_request() {
        let upstream_hits = Arc::new(AtomicUsize::new(0));
        let upstream_port = spawn_mock_upstream(upstream_hits.clone()).await;
        let socks_connects = Arc::new(AtomicUsize::new(0));
        let socks_port = spawn_forwarding_socks(socks_connects.clone()).await;
        let state = test_state(|cfg| {
            cfg.zen_target_base = format!("http://127.0.0.1:{upstream_port}/v1");
            cfg.warp_proxy_url = format!("socks5h://127.0.0.1:{socks_port}");
        });

        let response = forward(
            state.clone(),
            Endpoint::Chat,
            HeaderMap::new(),
            chat_request(),
        )
        .await;

        assert_ok_response(response).await;
        assert_eq!(socks_connects.load(Ordering::SeqCst), 1);
        assert_eq!(upstream_hits.load(Ordering::SeqCst), 1);
        assert!(!state.proxy_pool.warp_in_cooldown());
    }
}
