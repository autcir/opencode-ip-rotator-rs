//! Discovery and normalization of OpenCode's free model catalog.
//!
//! Periodically fetches `OPENCODE_MODELS_URL` and keeps only models whose
//! cost structure is entirely free (text input/output price == 0 and no other
//! nested non-zero `price`).

use serde_json::Value;

use crate::state::AppState;

fn zero_price(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_f64)
        .map(|v| v == 0.0)
        .unwrap_or(false)
}

fn any_nonzero_price(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            for (key, item) in map {
                if key == "price" {
                    if let Some(price) = item.as_f64() {
                        if price != 0.0 {
                            return true;
                        }
                    }
                } else if any_nonzero_price(item) {
                    return true;
                }
            }
            false
        }
        Value::Array(items) => items.iter().any(any_nonzero_price),
        _ => false,
    }
}

pub fn is_free_model(model: &Value) -> bool {
    let Some(cost) = model.get("cost").and_then(Value::as_object) else {
        return false;
    };
    let Some(text) = cost.get("text").and_then(Value::as_object) else {
        return false;
    };
    let input = text.get("input").and_then(Value::as_object);
    let output = text.get("output").and_then(Value::as_object);
    let (Some(input), Some(output)) = (input, output) else {
        return false;
    };
    if !(zero_price(input.get("price")) && zero_price(output.get("price"))) {
        return false;
    }
    let cost_value = model.get("cost").unwrap_or(&Value::Null);
    !any_nonzero_price(cost_value)
}

pub fn parse_free_models(payload: &Value) -> Vec<Value> {
    let Some(data) = payload.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for model in data {
        let Some(id) = model.get("id").and_then(Value::as_str) else {
            continue;
        };
        if id.is_empty() || seen.iter().any(|s| s == id) {
            continue;
        }
        match model.get("type") {
            None | Some(Value::Null) => {}
            Some(Value::String(t)) if t == "chat" => {}
            _ => continue,
        }
        if !is_free_model(model) {
            continue;
        }
        seen.push(id.to_string());
        out.push(model.clone());
    }
    out
}

pub async fn refresh_once(state: &AppState) -> bool {
    let response = state
        .probe
        .get(&state.cfg.models_url)
        .header("Accept", "application/json")
        .header("Authorization", "Bearer public")
        .header("User-Agent", state.cfg.user_agent())
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await;

    let payload = match response {
        Ok(resp) if resp.status().is_success() => match resp.json::<Value>().await {
            Ok(v) => v,
            Err(err) => {
                log::warn!("Auto-discovery failed ({err}); keeping last-known models.");
                return false;
            }
        },
        Ok(resp) => {
            log::warn!(
                "Auto-discovery returned HTTP {}; keeping last-known models.",
                resp.status()
            );
            return false;
        }
        Err(err) => {
            log::warn!("Auto-discovery failed ({err}); keeping last-known models.");
            return false;
        }
    };

    let models = parse_free_models(&payload);
    if models.is_empty() {
        log::warn!(
            "Auto-discovery returned 0 free models from {}; keeping existing list.",
            state.cfg.models_url
        );
        return false;
    }
    let count = models.len();
    if let Ok(mut guard) = state.models.write() {
        *guard = models;
    }
    state
        .metrics
        .discovered_models_count
        .store(count as u64, std::sync::atomic::Ordering::Relaxed);
    log::info!("Auto-discovery refreshed: {count} free models available.");
    true
}

pub async fn run(state: std::sync::Arc<AppState>) {
    let interval = state.cfg.model_discovery_interval.max(1);
    loop {
        refresh_once(&state).await;
        tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
    }
}
