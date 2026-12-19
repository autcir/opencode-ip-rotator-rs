use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode};
#[cfg(feature = "dashboard")]
use axum::response::Html;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::protocol::{Endpoint, now_secs};
use crate::rotator::ip_location;
use crate::state::AppState;
use crate::upstream::{forward, json_response};

pub fn app_router(state: Arc<AppState>) -> Router {
    let router: Router<Arc<AppState>> = Router::new()
        .route("/v1/chat/completions", post(chat_handler))
        .route("/v1/messages", post(messages_handler))
        .route("/v1/responses", post(responses_handler))
        .route("/v1/models", get(models_handler))
        .route("/health", get(health_handler))
        .route("/status", get(health_handler))
        .route("/metrics", get(metrics_handler))
        .route("/usage", get(usage_handler));
    dashboard_routes(router)
        .layer(DefaultBodyLimit::max(2_000_000))
        .with_state(state)
}

#[cfg(feature = "dashboard")]
fn dashboard_routes(router: Router<Arc<AppState>>) -> Router<Arc<AppState>> {
    router
        .route("/dashboard", get(dashboard_handler))
        .route("/dashboard/stats", get(dashboard_stats_handler))
}

#[cfg(not(feature = "dashboard"))]
fn dashboard_routes(router: Router<Arc<AppState>>) -> Router<Arc<AppState>> {
    router
}

pub fn admin_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(admin_health))
        .route("/status", get(admin_status))
        .route("/rotate", post(admin_rotate))
        .with_state(state)
}

async fn chat_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    forward(state, Endpoint::Chat, headers, body).await
}

async fn messages_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    forward(state, Endpoint::Messages, headers, body).await
}

async fn responses_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    forward(state, Endpoint::Responses, headers, body).await
}

async fn models_handler(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({"object": "list", "data": state.discovered_models()}))
}

async fn health_handler(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "status": "healthy",
        "timestamp": now_secs(),
        "uptime_seconds": state.metrics.uptime_seconds(),
        "discovered_models_count": state.discovered_models().len()
    }))
}

async fn warp_status(state: &AppState) -> Option<Value> {
    let url = format!(
        "{}/status",
        state.cfg.warp_rotator_url.trim_end_matches('/')
    );
    let resp = state
        .short_probe
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<Value>().await.ok().filter(|v| v.is_object())
}

fn ip_and_location_blocking(ip: Option<String>) -> Value {
    match ip {
        Some(ip) => Value::String(ip),
        None => Value::Null,
    }
}

async fn metrics_handler(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let accept = headers
        .get("accept")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if accept.contains("text/plain") || accept.contains("openmetrics") {
        return (
            StatusCode::OK,
            [("content-type", "text/plain; version=0.0.4; charset=utf-8")],
            state.metrics.prometheus(&state.usage),
        )
            .into_response();
    }

    let ip = state.rotator.egress_ip().await;
    let location = match &ip {
        Some(ip) => ip_location(&state.probe, ip).await,
        None => json!({"country": "Unknown", "countryCode": "UN", "flag": "🌐"}),
    };
    let warp = warp_status(&state).await;
    let warp_rotations = warp
        .as_ref()
        .and_then(|w| w.get("rotations"))
        .and_then(Value::as_u64);
    let rotation_count = warp_rotations.unwrap_or_else(|| state.rotator.rotation_count());
    let models = state.discovered_models();

    let body = json!({
        "total_requests": state.metrics.total_requests.load(Ordering::Relaxed),
        "successful_requests": state.metrics.successful_requests.load(Ordering::Relaxed),
        "rate_limited_requests": state.metrics.rate_limited_requests.load(Ordering::Relaxed),
        "failed_requests": state.metrics.failed_requests.load(Ordering::Relaxed),
        "rotation_count": rotation_count,
        "outbound_proxy_count": state.proxy_pool.len(),
        "verified_public_ip": ip_and_location_blocking(ip),
        "ip_probe_scope": "proxy_server_egress",
        "warp_reported_ip": warp.as_ref().and_then(|w| w.get("current_ip")).cloned().unwrap_or(Value::Null),
        "location": location,
        "uptime_seconds": state.metrics.uptime_seconds(),
        "discovered_models": models.iter().filter_map(|m| m.get("id").and_then(Value::as_str)).collect::<Vec<_>>(),
        "tokens_since_rotation": state.usage.tokens_since_rotation.load(Ordering::Relaxed),
        "requests_since_rotation": state.usage.requests_since_rotation.load(Ordering::Relaxed),
        "estimated_budget_tokens": state.usage.estimated_budget_tokens.load(Ordering::Relaxed),
        "auto_rotate_threshold_tokens": state.auto_rotate_threshold(),
        "auto_rotate_tokens": state.cfg.auto_rotate_tokens,
        "auto_rotate_preempt_ratio": state.cfg.auto_rotate_preempt_ratio,
        "quota_hits": state.usage.quota_hits.load(Ordering::Relaxed),
        "last_quota_hit_tokens": state.usage.last_quota_hit_tokens.load(Ordering::Relaxed),
        "rotation_scheduled": state.usage.rotation_scheduled.load(Ordering::Relaxed),
    });
    Json(body).into_response()
}

#[cfg(feature = "dashboard")]
async fn dashboard_stats_handler(State(state): State<Arc<AppState>>) -> Json<Value> {
    let ip = state.rotator.egress_ip().await;
    let location = match &ip {
        Some(ip) => ip_location(&state.probe, ip).await,
        None => json!({"country": "Unknown", "countryCode": "UN", "flag": "🌐"}),
    };
    let warp = warp_status(&state).await;
    let warp_rotations = warp
        .as_ref()
        .and_then(|w| w.get("rotations"))
        .and_then(Value::as_u64);
    let models = state.discovered_models();
    let model_usage = state.db.load_all_usage();
    let recent_ips = state.db.get_recent_ips(10);

    let body = json!({
        "verified_ip": ip_and_location_blocking(ip),
        "ip_probe_scope": "proxy_server_egress",
        "warp_reported_ip": warp.as_ref().and_then(|w| w.get("current_ip")).cloned().unwrap_or(Value::Null),
        "location": location,
        "total_requests": state.metrics.total_requests.load(Ordering::Relaxed),
        "successful_requests": state.metrics.successful_requests.load(Ordering::Relaxed),
        "rate_limited_requests": state.metrics.rate_limited_requests.load(Ordering::Relaxed),
        "failed_requests": state.metrics.failed_requests.load(Ordering::Relaxed),
        "rotation_count": warp_rotations.unwrap_or_else(|| state.rotator.rotation_count()),
        "rotator_status": if warp.is_some() { "online" } else { "unavailable" },
        "uptime_seconds": state.metrics.uptime_seconds(),
        "active_models_count": models.len(),
        "models": models,
        "model_usage": model_usage,
        "recent_ips": recent_ips,
        "tokens_since_rotation": state.usage.tokens_since_rotation.load(Ordering::Relaxed),
        "requests_since_rotation": state.usage.requests_since_rotation.load(Ordering::Relaxed),
        "estimated_budget_tokens": state.usage.estimated_budget_tokens.load(Ordering::Relaxed),
        "auto_rotate_threshold_tokens": state.auto_rotate_threshold(),
        "quota_hits": state.usage.quota_hits.load(Ordering::Relaxed),
        "last_quota_hit_tokens": state.usage.last_quota_hit_tokens.load(Ordering::Relaxed),
        "quota_observations": state.db.get_quota_observations(10),
    });
    Json(body)
}

async fn usage_handler(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "current_ip": state.rotator.current_ip(),
        "tokens_since_rotation": state.usage.tokens_since_rotation.load(Ordering::Relaxed),
        "requests_since_rotation": state.usage.requests_since_rotation.load(Ordering::Relaxed),
        "estimated_budget_tokens": state.usage.estimated_budget_tokens.load(Ordering::Relaxed),
        "auto_rotate_threshold_tokens": state.auto_rotate_threshold(),
        "auto_rotate_tokens": state.cfg.auto_rotate_tokens,
        "auto_rotate_preempt_ratio": state.cfg.auto_rotate_preempt_ratio,
        "quota_hits": state.usage.quota_hits.load(Ordering::Relaxed),
        "last_quota_hit_tokens": state.usage.last_quota_hit_tokens.load(Ordering::Relaxed),
        "rotation_scheduled": state.usage.rotation_scheduled.load(Ordering::Relaxed),
        "quota_observations": state.db.get_quota_observations(10),
    }))
}

#[cfg(feature = "dashboard")]
async fn dashboard_handler() -> Html<&'static str> {
    Html(include_str!("dashboard.html"))
}

// ---------------------------------------------------------------------------
// Rotator admin API (default 127.0.0.1:8001)
// ---------------------------------------------------------------------------

async fn admin_health(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "status": "healthy",
        "current_ip": state.rotator.current_ip(),
        "rotations": state.rotator.rotation_count()
    }))
}

async fn admin_status(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "current_ip": state.rotator.current_ip(),
        "rotations": state.rotator.rotation_count(),
        "history": state.rotator.history_json()
    }))
}

async fn admin_rotate(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !state.cfg.rotator_token.is_empty() {
        let provided = headers
            .get("x-rotator-token")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if provided != state.cfg.rotator_token {
            return json_response(403, &json!({"status": "forbidden"}), vec![]);
        }
    }
    let success = state.rotator.rotate("Remote HTTP Dashboard Trigger").await;
    json_response(
        200,
        &json!({
            "status": if success { "success" } else { "failed" },
            "verified_ip": state.rotator.current_ip()
        }),
        vec![],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use tower_service::Service;

    static NEXT_DB: AtomicU64 = AtomicU64::new(0);

    fn test_state() -> Arc<AppState> {
        let mut cfg = crate::config::Config::from_env();
        let n = NEXT_DB.fetch_add(1, Ordering::Relaxed);
        cfg.metrics_db_path = std::env::temp_dir().join(format!(
            "opencode-ip-rotator-routes-{}-{}.db",
            std::process::id(),
            n
        ));
        cfg.proxy_list_file = cfg.metrics_db_path.with_extension("proxies.txt");
        Arc::new(AppState::new(cfg))
    }

    async fn status(app: &mut Router, uri: &str) -> StatusCode {
        let request = axum::http::Request::builder()
            .uri(uri)
            .body(axum::body::Body::empty())
            .expect("request");
        app.call(request).await.expect("router response").status()
    }

    #[tokio::test]
    async fn dashboard_route_follows_the_feature_flag() {
        let mut app = app_router(test_state());
        assert_eq!(status(&mut app, "/health").await, StatusCode::OK);
        #[cfg(feature = "dashboard")]
        assert_eq!(status(&mut app, "/dashboard").await, StatusCode::OK);
        #[cfg(not(feature = "dashboard"))]
        {
            assert_eq!(status(&mut app, "/dashboard").await, StatusCode::NOT_FOUND);
            assert_eq!(
                status(&mut app, "/dashboard/stats").await,
                StatusCode::NOT_FOUND
            );
        }
    }
}
