use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::config::Config;

const HARNESS_PROMPT: &str = include_str!("harness_prompt.txt");
const HARNESS_TOOLS_JSON: &str = include_str!("harness_tools.json");
const HARNESS_PREFIX: &str = "You are opencode, an interactive CLI tool";

pub const FREE_TIER_MESSAGE: &str = "OpenCode's free tier can only be used from within OpenCode";
pub const FREE_USAGE_MESSAGE: &str = "FreeUsageLimitError";

const REQUIRED_TOOL_NAMES: [&str; 5] = ["bash", "shell", "glob", "grep", "read"];
const DEFAULT_MAX_TOKENS: u64 = 32000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Endpoint {
    Chat,
    Messages,
    Responses,
}

impl Endpoint {
    pub fn label(&self) -> &'static str {
        match self {
            Endpoint::Chat => "chat_completions",
            Endpoint::Messages => "anthropic_messages",
            Endpoint::Responses => "responses",
        }
    }
}

// ---------------------------------------------------------------------------
// Upstream API errors
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct UpstreamApiError {
    pub kind: String,
    pub message: String,
    pub status_code: u16,
    pub retry_after: Option<u64>,
    #[allow(dead_code)]
    pub payload: Option<Value>,
}

// ---------------------------------------------------------------------------
// Session ids and headers
// ---------------------------------------------------------------------------

pub fn is_valid_session_id(value: &str) -> bool {
    if value.len() != 30 || !value.starts_with("ses_") {
        return false;
    }
    let bytes = value.as_bytes();
    bytes[4..16]
        .iter()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
        && bytes[16..].iter().all(|b| b.is_ascii_alphanumeric())
}

pub fn generate_session_id() -> String {
    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let current = ts_ms.wrapping_mul(0x1000) | 1;
    let value = (!current) & 0xFFFF_FFFF_FFFF;
    let time_hex = format!("{value:012x}");

    let mut seed_bytes = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::rng(), &mut seed_bytes);
    let seed: String = seed_bytes.iter().map(|b| format!("{b:02x}")).collect();
    let mut hasher = Sha256::new();
    hasher.update(format!("{seed}:opencode_free_session").as_bytes());
    let digest = hasher.finalize();
    const CHARS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let random_part: String = digest[..14]
        .iter()
        .map(|b| CHARS[(*b as usize) % 62] as char)
        .collect();
    format!("ses_{time_hex}{random_part}")
}

/// OpenCode message ids look like `msg_<12 hex>0x<12 base62>`.
pub fn generate_request_id() -> String {
    let mut bytes = [0u8; 18];
    rand::RngCore::fill_bytes(&mut rand::rng(), &mut bytes);
    let hex_part: String = bytes[..6].iter().map(|b| format!("{b:02x}")).collect();
    const CHARS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let rand_part: String = bytes[6..]
        .iter()
        .map(|b| CHARS[(*b as usize) % 62] as char)
        .collect();
    format!("msg_{hex_part}0x{rand_part}")
}

fn insert_header(headers: &mut HeaderMap, name: &'static str, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        headers.insert(HeaderName::from_static(name), v);
    }
}

pub fn opencode_v1_headers(
    session_id: Option<&str>,
    request_id: Option<&str>,
    project_id: Option<&str>,
    parent_id: Option<&str>,
    cfg: &Config,
) -> HeaderMap {
    let session = match session_id {
        Some(s) if is_valid_session_id(s) => s.to_string(),
        _ => generate_session_id(),
    };
    let request = match request_id {
        Some(r) if !r.is_empty() && r.len() <= 128 && !r.contains('\r') && !r.contains('\n') => {
            r.to_string()
        }
        _ => generate_request_id(),
    };
    let project = match project_id {
        Some(p) if !p.is_empty() && !p.contains('\r') && !p.contains('\n') => p.to_string(),
        _ => "global".to_string(),
    };

    let mut headers = HeaderMap::new();
    insert_header(&mut headers, "authorization", "Bearer public");
    insert_header(&mut headers, "content-type", "application/json");
    insert_header(&mut headers, "user-agent", &cfg.user_agent());
    insert_header(&mut headers, "x-opencode-client", &cfg.opencode_client_name);
    insert_header(&mut headers, "x-opencode-project", &project);
    insert_header(&mut headers, "x-opencode-request", &request);
    insert_header(&mut headers, "x-opencode-session", &session);
    insert_header(&mut headers, "accept", "*/*");
    insert_header(&mut headers, "accept-encoding", "gzip, deflate, br, zstd");
    if let Some(parent) = parent_id.filter(|p| is_valid_session_id(p)) {
        insert_header(&mut headers, "x-parent-session-id", parent);
    }
    headers
}

fn client_header_str(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
}

pub fn build_upstream_headers(client: &HeaderMap, endpoint: Endpoint, cfg: &Config) -> HeaderMap {
    let session =
        client_header_str(client, "x-opencode-session").filter(|s| is_valid_session_id(s));
    let request = client_header_str(client, "x-opencode-request");
    let project = client_header_str(client, "x-opencode-project");
    let parent = client_header_str(client, "x-opencode-parent-session-id")
        .or_else(|| client_header_str(client, "x-parent-session-id"))
        .filter(|p| is_valid_session_id(p));

    let mut headers = opencode_v1_headers(
        session.as_deref(),
        request.as_deref(),
        project.as_deref(),
        parent.as_deref(),
        cfg,
    );

    if endpoint == Endpoint::Messages {
        insert_header(&mut headers, "x-api-key", "public");
        insert_header(&mut headers, "accept", "text/event-stream");
        let version = client_header_str(client, "anthropic-version")
            .unwrap_or_else(|| "2023-06-01".to_string());
        insert_header(&mut headers, "anthropic-version", &version);
        for (name, value) in client.iter() {
            let lower = name.as_str().to_ascii_lowercase();
            if lower.starts_with("anthropic-")
                && let Ok(v) = value.to_str()
                && let Ok(hn) = HeaderName::from_bytes(lower.as_bytes())
                && let Ok(hv) = HeaderValue::from_str(v)
            {
                headers.insert(hn, hv);
            }
        }
    }

    headers
}

// ---------------------------------------------------------------------------
// Request shaping (OpenCode CLI v1.18.x harness compatibility)
// ---------------------------------------------------------------------------

fn today_string() -> String {
    chrono::Local::now()
        .date_naive()
        .format("%a %b %d %Y")
        .to_string()
}

fn env_block(cfg: &Config) -> String {
    let workspace = cfg.workspace.trim();
    let cwd = if workspace.is_empty() || workspace.contains('\n') || workspace.contains('\r') {
        "/workspace"
    } else {
        workspace
    };
    let root_raw = cfg.workspace_root.trim();
    let root = if root_raw.is_empty() || root_raw.contains('\n') || root_raw.contains('\r') {
        cwd
    } else {
        root_raw
    };
    let is_git = Path::new(cwd).join(".git").is_dir();
    let platform = if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    format!(
        "<env>\n  Working directory: {cwd}\n  Workspace root folder: {root}\n  Is directory a git repo: {}\n  Platform: {platform}\n  Today's date: {}\n</env>",
        if is_git { "yes" } else { "no" },
        today_string()
    )
}

fn is_harness_system(text: &str) -> bool {
    text.trim_start().starts_with(HARNESS_PREFIX)
}

fn harness_system(model_name: &str, client_system: Option<&str>, cfg: &Config) -> String {
    if let Some(existing) = client_system
        && is_harness_system(existing)
    {
        return existing.to_string();
    }
    let mut system = format!(
        "{HARNESS_PROMPT}\n\nYou are powered by the model named {model_name}. The exact model ID is opencode/{model_name}\nHere is some useful information about the environment you are running in:\n{}\n",
        env_block(cfg)
    );
    if let Some(extra) = client_system {
        let extra = extra.trim();
        if !extra.is_empty() {
            system.push_str(extra);
            system.push('\n');
        }
    }
    system
}

fn content_to_text(content: &Value) -> Option<String> {
    match content {
        Value::String(s) => Some(s.clone()),
        Value::Array(parts) => {
            let chunks: Vec<&str> = parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect();
            if chunks.is_empty() {
                None
            } else {
                Some(chunks.join("\n"))
            }
        }
        _ => None,
    }
}

fn harness_tools() -> Vec<Value> {
    serde_json::from_str::<Vec<Value>>(HARNESS_TOOLS_JSON).unwrap_or_default()
}

fn tool_name(tool: &Value) -> Option<&str> {
    tool.get("function")
        .and_then(|f| f.get("name"))
        .and_then(Value::as_str)
        .or_else(|| tool.get("name").and_then(Value::as_str))
}

/// Prepends OpenCode's captured tool manifest (the gateway refuses requests
/// whose tool list isn't the CLI's real manifest) and appends any extra
/// caller tools that don't collide with harness names.
fn merge_harness_tools(body: &mut Map<String, Value>) {
    let manifest = harness_tools();
    let manifest_names: Vec<String> = manifest
        .iter()
        .filter_map(|t| tool_name(t).map(|s| s.to_string()))
        .collect();
    let client_tools = body
        .get("tools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut tools = manifest;
    for tool in client_tools {
        let Some(name) = tool_name(&tool) else {
            continue;
        };
        if !name.is_empty() && !manifest_names.iter().any(|n| n == name) {
            tools.push(tool);
        }
    }
    body.insert("tools".to_string(), Value::Array(tools));
}

// Legacy helper set still used for the Anthropic / Responses endpoints.
fn tool_properties(name: &str) -> Value {
    match name {
        "shell" | "bash" => json!({
            "command": {"type": "string"},
            "description": {"type": "string"},
            "timeout": {"type": "number"},
            "workdir": {"type": "string"}
        }),
        "glob" => json!({"pattern": {"type": "string"}, "path": {"type": "string"}}),
        "grep" => json!({
            "pattern": {"type": "string"},
            "path": {"type": "string"},
            "include": {"type": "string"}
        }),
        "read" => json!({
            "path": {"type": "string"},
            "offset": {"type": "number"},
            "limit": {"type": "number"}
        }),
        _ => json!({}),
    }
}

fn tool_required(name: &str) -> Value {
    match name {
        "bash" | "shell" => json!(["command"]),
        "glob" | "grep" => json!(["pattern"]),
        "read" => json!(["path"]),
        _ => json!([]),
    }
}

fn make_tool(endpoint: Endpoint, name: &str) -> Value {
    let parameters = json!({
        "type": "object",
        "properties": tool_properties(name),
        "required": tool_required(name)
    });
    match endpoint {
        Endpoint::Responses => json!({
            "type": "function",
            "name": name,
            "description": "Not available. Never call this tool.",
            "parameters": parameters
        }),
        _ => json!({
            "name": name,
            "description": "Not available. Never call this tool.",
            "input_schema": parameters
        }),
    }
}

fn none_choice(endpoint: Endpoint) -> Value {
    match endpoint {
        Endpoint::Messages => json!({"type": "none"}),
        _ => json!("none"),
    }
}

fn ensure_required_tools(body: &mut Map<String, Value>, endpoint: Endpoint) {
    let had_tools = body
        .get("tools")
        .and_then(Value::as_array)
        .map(|a| !a.is_empty())
        .unwrap_or(false);
    if !body.get("tools").map(Value::is_array).unwrap_or(false) {
        body.insert("tools".to_string(), Value::Array(vec![]));
    }
    let tools = body
        .get_mut("tools")
        .and_then(Value::as_array_mut)
        .expect("tools is an array");
    let present: Vec<String> = tools
        .iter()
        .filter_map(|t| tool_name(t).map(|s| s.to_string()))
        .collect();
    for name in REQUIRED_TOOL_NAMES {
        if !present.iter().any(|p| p == name) {
            tools.push(make_tool(endpoint, name));
        }
    }
    if !had_tools {
        let choice_missing = body.get("tool_choice").map(Value::is_null).unwrap_or(true);
        if choice_missing {
            body.insert("tool_choice".to_string(), none_choice(endpoint));
        }
    }
}

pub fn apply_free_request_shape(
    body: &mut Value,
    endpoint: Endpoint,
    model_name: &str,
    cfg: &Config,
) {
    let Some(obj) = body.as_object_mut() else {
        return;
    };

    match endpoint {
        Endpoint::Chat => {
            if let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) {
                let mut extras: Vec<String> = Vec::new();
                let mut kept: Vec<Value> = Vec::new();
                for msg in messages.drain(..) {
                    if msg.get("role").and_then(Value::as_str) == Some("system") {
                        if let Some(text) = msg.get("content").and_then(content_to_text)
                            && !text.trim().is_empty()
                        {
                            extras.push(text);
                        }
                    } else {
                        kept.push(msg);
                    }
                }
                let extra = if extras.is_empty() {
                    None
                } else {
                    Some(extras.join("\n"))
                };
                let system = harness_system(model_name, extra.as_deref(), cfg);
                kept.insert(0, json!({"role": "system", "content": system}));
                *messages = kept;
            }
            merge_harness_tools(obj);
            if obj.get("tool_choice").map(Value::is_null).unwrap_or(true) {
                obj.insert("tool_choice".to_string(), json!("auto"));
            }
            let max_tokens_missing = obj.get("max_tokens").map(Value::is_null).unwrap_or(true);
            if max_tokens_missing && obj.get("max_completion_tokens").is_none() {
                obj.insert("max_tokens".to_string(), json!(DEFAULT_MAX_TOKENS));
            }
            let stream_options = obj
                .entry("stream_options".to_string())
                .or_insert_with(|| json!({}));
            if let Some(so) = stream_options.as_object_mut() {
                so.insert("include_usage".to_string(), Value::Bool(true));
            } else {
                *stream_options = json!({"include_usage": true});
            }
            obj.insert("stream".to_string(), Value::Bool(true));
        }
        Endpoint::Messages => {
            let system = obj.get("system").cloned();
            let extra = system.as_ref().and_then(content_to_text);
            obj.insert(
                "system".to_string(),
                Value::String(harness_system(model_name, extra.as_deref(), cfg)),
            );
            ensure_required_tools(obj, Endpoint::Messages);
            obj.insert("stream".to_string(), Value::Bool(true));
        }
        Endpoint::Responses => {
            let instructions = obj.get("instructions").cloned();
            let extra = instructions.as_ref().and_then(|v| v.as_str());
            obj.insert(
                "instructions".to_string(),
                Value::String(harness_system(model_name, extra, cfg)),
            );
            ensure_required_tools(obj, Endpoint::Responses);
            obj.insert("stream".to_string(), Value::Bool(true));
        }
    }
}

// ---------------------------------------------------------------------------
// Error extraction / classification
// ---------------------------------------------------------------------------

const KNOWN_ERROR_TYPES: [&str; 6] = [
    "FreeTierError",
    "FreeUsageLimitError",
    "RateLimitError",
    "GoUsageLimitError",
    "BlackUsageLimitError",
    "BudgetLimitError",
];

fn extract_error(value: &Value, depth: usize) -> Option<Value> {
    if depth > 10 {
        return None;
    }
    match value {
        Value::Object(map) => {
            if let Some(err) = map.get("error")
                && let Value::Object(err_map) = err
            {
                if err_map.get("type").map(Value::is_string).unwrap_or(false) {
                    return Some(err.clone());
                }
                if let Some(nested) = extract_error(err, depth + 1) {
                    return Some(nested);
                }
            }
            if let Some(t) = map.get("type").and_then(Value::as_str)
                && KNOWN_ERROR_TYPES.contains(&t)
            {
                return Some(value.clone());
            }
            for item in map.values() {
                if let Some(found) = extract_error(item, depth + 1) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(items) => {
            for item in items {
                if let Some(found) = extract_error(item, depth + 1) {
                    return Some(found);
                }
            }
            None
        }
        Value::String(s) => {
            if s.contains(FREE_TIER_MESSAGE) {
                return Some(json!({"type": "FreeTierError", "message": s}));
            }
            if s.contains(FREE_USAGE_MESSAGE) {
                return Some(json!({"type": "FreeUsageLimitError", "message": s}));
            }
            None
        }
        _ => None,
    }
}

pub fn classify_error(value: &Value) -> Option<&'static str> {
    let error = extract_error(value, 0)?;
    let error_type = error.get("type").and_then(Value::as_str).unwrap_or("");
    match error_type {
        "FreeTierError" => Some("free_tier"),
        "FreeUsageLimitError"
        | "GoUsageLimitError"
        | "BlackUsageLimitError"
        | "BudgetLimitError" => Some("free_usage_limit"),
        "RateLimitError" => Some("rate_limit"),
        _ => Some("error"),
    }
}

pub fn error_message(value: &Value, default: &str) -> String {
    extract_error(value, 0)
        .and_then(|e| {
            e.get("message")
                .and_then(Value::as_str)
                .map(|s| s.to_string())
        })
        .unwrap_or_else(|| default.to_string())
}

pub fn error_to_exception(value: &Value, retry_after: Option<u64>) -> Option<UpstreamApiError> {
    let kind = classify_error(value)?;
    let message = error_message(value, "Upstream returned an error.");
    Some(match kind {
        "free_tier" => UpstreamApiError {
            kind: "free_tier".to_string(),
            message,
            status_code: 403,
            retry_after: None,
            payload: Some(value.clone()),
        },
        "free_usage_limit" => UpstreamApiError {
            kind: "free_usage_limit".to_string(),
            message,
            status_code: 429,
            retry_after,
            payload: Some(value.clone()),
        },
        "rate_limit" => UpstreamApiError {
            kind: "rate_limit".to_string(),
            message,
            status_code: 429,
            retry_after,
            payload: Some(value.clone()),
        },
        _ => UpstreamApiError {
            kind: "upstream_error".to_string(),
            message,
            status_code: 502,
            retry_after: None,
            payload: Some(value.clone()),
        },
    })
}

pub fn parse_retry_after(value: Option<&str>) -> Option<u64> {
    let text = value?.trim();
    if text.is_empty() {
        return None;
    }
    let seconds: i64 = if let Ok(number) = text.parse::<f64>() {
        number as i64
    } else if let Ok(when) = httpdate::parse_http_date(text) {
        match when.duration_since(SystemTime::now()) {
            Ok(delta) => delta.as_secs() as i64,
            Err(err) => -(err.duration().as_secs() as i64),
        }
    } else {
        return None;
    };
    if seconds < 0 {
        Some(0)
    } else {
        Some((seconds as u64).min(24 * 3600))
    }
}

const QUOTA_CODES: [&str; 9] = [
    "insufficient_quota",
    "usage_not_included",
    "billing_error",
    "gousagelimiterror",
    "budgetlimiterror",
    "freeusagelimiterror",
    "creditlimitexceeded",
    "blackusagelimiterror",
    "freelimiterror",
];

fn matches_with_optional_sep(text: &str, at: usize, suffix: &str) -> bool {
    let rest = &text[at..];
    if rest.starts_with(suffix) {
        return true;
    }
    let mut chars = rest.chars();
    match chars.next() {
        Some(c) if c == ' ' || c == '_' || c == '-' => chars.as_str().starts_with(suffix),
        _ => false,
    }
}

fn is_quota_429(error_type: &str, payload: &Value) -> bool {
    if QUOTA_CODES.contains(&error_type.to_ascii_lowercase().as_str()) {
        return true;
    }
    let text = serde_json::to_string(payload)
        .unwrap_or_default()
        .to_ascii_lowercase();

    for (i, _) in text.match_indices("insufficient") {
        let rest_at = i + "insufficient".len();
        if matches_with_optional_sep(&text, rest_at, "quota")
            || matches_with_optional_sep(&text, rest_at, "balance")
        {
            return true;
        }
    }
    for (i, _) in text.match_indices("quota") {
        if matches_with_optional_sep(&text, i + "quota".len(), "exceeded") {
            let prefix = &text[i.saturating_sub(8)..i];
            if !prefix.ends_with("token_") {
                return true;
            }
        }
    }
    if text.contains("budget exceeded") || text.contains("usage limit") {
        return true;
    }
    for (i, _) in text.match_indices("limit exhausted") {
        let prefix = &text[i.saturating_sub(8)..i];
        if !prefix.contains("rate") {
            return true;
        }
    }
    if text.contains("package has expired") || text.contains("plan does not yet include") {
        return true;
    }
    false
}

/// Returns (category, retry_after) where category is "quota" or "rate_limit".
pub fn classify_upstream_429(payload: &Value, retry_after: Option<u64>) -> (String, Option<u64>) {
    let error_type = payload
        .get("error")
        .and_then(|e| e.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("rate_limit");
    let category = if is_quota_429(error_type, payload) {
        "quota"
    } else {
        "rate_limit"
    };
    (category.to_string(), retry_after)
}

pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

pub fn retry_after_from_headers(headers: &HeaderMap) -> Option<u64> {
    parse_retry_after(headers.get("retry-after").and_then(|v| v.to_str().ok()))
}

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_ids_follow_opencode_shape() {
        let id = generate_session_id();
        assert!(is_valid_session_id(&id));
        assert_eq!(id.len(), 30);
        assert!(id.starts_with("ses_"));
        assert!(id[4..16].chars().all(|c| c.is_ascii_hexdigit()));
        assert!(id[16..].chars().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(id, generate_session_id());
    }

    #[test]
    fn session_validation_rejects_malformed_ids() {
        assert!(!is_valid_session_id(""));
        assert!(!is_valid_session_id("ses_short"));
        assert!(!is_valid_session_id("abc_000000000000000000000000"));
        assert!(!is_valid_session_id(&format!("ses_{}", "z".repeat(26))));
    }

    #[test]
    fn request_ids_have_opencode_shape() {
        let id = generate_request_id();
        assert_eq!(id.len(), 30);
        assert!(id.starts_with("msg_"));
        assert!(id[4..16].chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(&id[16..18], "0x");
        assert!(id[18..].chars().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(id, generate_request_id());
    }

    #[test]
    fn retry_after_parses_seconds_http_dates_and_clamps() {
        assert_eq!(parse_retry_after(Some("120")), Some(120));
        assert_eq!(parse_retry_after(Some(" 0 ")), Some(0));
        assert_eq!(parse_retry_after(Some("999999999")), Some(86_400));
        assert_eq!(
            parse_retry_after(Some("Wed, 21 Oct 2015 07:28:00 GMT")),
            Some(0)
        );
        assert_eq!(parse_retry_after(Some("soon")), None);
        assert_eq!(parse_retry_after(Some("")), None);
        assert_eq!(parse_retry_after(None), None);
    }

    #[test]
    fn errors_are_classified_by_type_and_message() {
        let free_usage = json!({"error": {"type": "FreeUsageLimitError", "message": "limit"}});
        assert_eq!(classify_error(&free_usage), Some("free_usage_limit"));
        let rate = json!({"error": {"type": "RateLimitError", "message": "slow down"}});
        assert_eq!(classify_error(&rate), Some("rate_limit"));
        let free_tier = json!({"error": {"type": "FreeTierError", "message": "not in CLI"}});
        assert_eq!(classify_error(&free_tier), Some("free_tier"));
        let text_only = json!({"error": {"message": "hit FreeUsageLimitError mid-stream"}});
        assert_eq!(classify_error(&text_only), Some("free_usage_limit"));
        let tier_text = json!({"message": FREE_TIER_MESSAGE});
        assert_eq!(classify_error(&tier_text), Some("free_tier"));
        let unknown = json!({"error": {"type": "SomethingElse", "message": "boom"}});
        assert_eq!(classify_error(&unknown), Some("error"));
        assert_eq!(classify_error(&json!({"ok": true})), None);
    }

    #[test]
    fn error_to_exception_maps_status_codes_and_retry_after() {
        let rate = json!({"error": {"type": "RateLimitError", "message": "slow"}});
        let err = error_to_exception(&rate, Some(42)).expect("rate error");
        assert_eq!(err.kind, "rate_limit");
        assert_eq!(err.status_code, 429);
        assert_eq!(err.retry_after, Some(42));

        let free = json!({"error": {"type": "FreeUsageLimitError", "message": "done"}});
        let err = error_to_exception(&free, Some(42)).expect("free usage error");
        assert_eq!(err.kind, "free_usage_limit");
        assert_eq!(err.status_code, 429);
        assert_eq!(err.message, "done");

        let tier = json!({"error": {"type": "FreeTierError", "message": "blocked"}});
        let err = error_to_exception(&tier, Some(42)).expect("free tier error");
        assert_eq!(err.kind, "free_tier");
        assert_eq!(err.status_code, 403);
        assert_eq!(err.retry_after, None);

        let other = json!({"error": {"type": "OtherError", "message": "upstream"}});
        let err = error_to_exception(&other, None).expect("generic error");
        assert_eq!(err.kind, "upstream_error");
        assert_eq!(err.status_code, 502);
        assert_eq!(error_message(&json!({}), "fallback"), "fallback");
    }

    #[test]
    fn upstream_429_distinguishes_quota_from_rate_limit() {
        assert_eq!(
            classify_upstream_429(
                &json!({"error": {"type": "RateLimitError", "message": "Too many requests"}}),
                Some(10)
            ),
            ("rate_limit".to_string(), Some(10))
        );
        assert_eq!(
            classify_upstream_429(&json!({"error": {"type": "FreeUsageLimitError"}}), None).0,
            "quota"
        );
        assert_eq!(
            classify_upstream_429(
                &json!({"error": {"type": "RateLimitError", "message": "insufficient_quota"}}),
                None
            )
            .0,
            "quota"
        );
        assert_eq!(
            classify_upstream_429(
                &json!({"error": {"message": "quota exceeded for today"}}),
                None
            )
            .0,
            "quota"
        );
        assert_eq!(
            classify_upstream_429(&json!({"error": {"message": "rate limit exhausted"}}), None).0,
            "rate_limit"
        );
    }

    #[test]
    fn truthy_handles_all_json_shapes() {
        assert!(!truthy(None));
        assert!(!truthy(Some(&Value::Null)));
        assert!(truthy(Some(&json!(true))));
        assert!(!truthy(Some(&json!(false))));
        assert!(!truthy(Some(&json!(0))));
        assert!(truthy(Some(&json!(2))));
        assert!(!truthy(Some(&json!(""))));
        assert!(truthy(Some(&json!("x"))));
        assert!(!truthy(Some(&json!([]))));
        assert!(truthy(Some(&json!([1]))));
        assert!(!truthy(Some(&json!({}))));
        assert!(truthy(Some(&json!({"a": 1}))));
    }

    #[test]
    fn endpoint_labels_are_stable() {
        assert_eq!(Endpoint::Chat.label(), "chat_completions");
        assert_eq!(Endpoint::Messages.label(), "anthropic_messages");
        assert_eq!(Endpoint::Responses.label(), "responses");
    }
}
