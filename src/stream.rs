//! SSE parsing, stream aggregation (non-streaming clients) and line readers.

use std::collections::BTreeMap;
use std::pin::Pin;
use std::time::Duration;

use bytes::Bytes;
use futures_util::Stream;
use futures_util::StreamExt;
use serde_json::{Map, Value, json};

use crate::http::response_data_stream;
use crate::protocol::{UpstreamApiError, error_to_exception, now_secs};

pub enum CollectError {
    Api(UpstreamApiError),
    Stream(String),
}

pub struct SseReader {
    stream: Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>,
    buf: Vec<u8>,
    eof: bool,
    read_timeout: Option<Duration>,
}

impl SseReader {
    pub fn new(
        response: hyper::Response<hyper::body::Incoming>,
        read_timeout: Option<Duration>,
    ) -> Self {
        Self {
            stream: Box::pin(response_data_stream(response)),
            buf: Vec::new(),
            eof: false,
            read_timeout,
        }
    }

    pub async fn next_line(&mut self) -> Result<Option<Vec<u8>>, std::io::Error> {
        loop {
            if let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
                let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(Some(line));
            }
            if self.eof {
                if self.buf.is_empty() {
                    return Ok(None);
                }
                let line = std::mem::take(&mut self.buf);
                return Ok(Some(line));
            }
            let next = self.stream.next();
            let item = match self.read_timeout {
                Some(timeout) => match tokio::time::timeout(timeout, next).await {
                    Ok(item) => item,
                    Err(_) => {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "upstream stream timed out",
                        ));
                    }
                },
                None => next.await,
            };
            match item {
                Some(Ok(chunk)) => self.buf.extend_from_slice(&chunk),
                Some(Err(err)) => return Err(err),
                None => self.eof = true,
            }
        }
    }
}

pub fn parse_sse_line(line: &[u8]) -> Option<Value> {
    let text = String::from_utf8_lossy(line);
    let text = text.trim();
    if text.is_empty() || text.starts_with(':') {
        return None;
    }
    let text = match text.strip_prefix("data:") {
        Some(rest) => rest.trim(),
        None => text,
    };
    if text.is_empty() || text == "[DONE]" {
        return None;
    }
    let value: Value = serde_json::from_str(text).ok()?;
    if value.is_object() { Some(value) } else { None }
}

fn str_at<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn non_empty_str_at<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    str_at(value, key).filter(|s| !s.is_empty())
}

// ---------------------------------------------------------------------------
// Chat Completions accumulation
// ---------------------------------------------------------------------------

struct ChatToolCall {
    id: String,
    kind: String,
    name: String,
    arguments: String,
}

struct ChatState {
    id: String,
    created: i64,
    model: String,
    content_parts: Vec<String>,
    reasoning_parts: Vec<String>,
    reasoning_details: Vec<Value>,
    refusal_parts: Vec<String>,
    tool_calls: BTreeMap<i64, ChatToolCall>,
    finish_reason: Option<String>,
    usage: Option<Value>,
}

fn accumulate_chat_chunk(payload: &Value, state: &mut ChatState) {
    if let Some(id) = non_empty_str_at(payload, "id") {
        state.id = id.to_string();
    }
    if let Some(created) = payload.get("created").and_then(Value::as_i64)
        && created != 0
    {
        state.created = created;
    }
    if let Some(model) = non_empty_str_at(payload, "model") {
        state.model = model.to_string();
    }
    if let Some(usage) = payload.get("usage").filter(|u| u.is_object()) {
        state.usage = Some(usage.clone());
    }

    let Some(choices) = payload.get("choices").and_then(Value::as_array) else {
        return;
    };
    for choice in choices {
        if !choice.is_object() {
            continue;
        }
        let delta = choice
            .get("delta")
            .filter(|d| d.is_object())
            .or_else(|| choice.get("message").filter(|d| d.is_object()))
            .or_else(|| choice.get("delta").filter(|d| d.is_object()));

        if let Some(delta) = delta {
            match delta.get("content") {
                Some(Value::String(text)) => state.content_parts.push(text.clone()),
                Some(Value::Array(parts)) => {
                    for part in parts {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            state.content_parts.push(text.to_string());
                        }
                    }
                }
                _ => {}
            }
            let reasoning = non_empty_str_at(delta, "reasoning_content")
                .or_else(|| non_empty_str_at(delta, "reasoning"));
            if let Some(reasoning) = reasoning {
                state.reasoning_parts.push(reasoning.to_string());
            }
            if let Some(details) = delta.get("reasoning_details").and_then(Value::as_array) {
                for detail in details {
                    if !detail.is_object() {
                        continue;
                    }
                    state.reasoning_details.push(detail.clone());
                    if let Some(text) = detail.get("text").and_then(Value::as_str) {
                        state.reasoning_parts.push(text.to_string());
                    }
                }
            }
            if let Some(refusal) = delta.get("refusal").and_then(Value::as_str) {
                state.refusal_parts.push(refusal.to_string());
            }
            if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                let count = tool_calls.len();
                for (pos, tc) in tool_calls.iter().enumerate() {
                    if !tc.is_object() {
                        continue;
                    }
                    let index = tc
                        .get("index")
                        .and_then(Value::as_i64)
                        .unwrap_or(if count > 1 { pos as i64 } else { 0 });
                    let entry = state
                        .tool_calls
                        .entry(index)
                        .or_insert_with(|| ChatToolCall {
                            id: String::new(),
                            kind: "function".to_string(),
                            name: String::new(),
                            arguments: String::new(),
                        });
                    if let Some(id) = non_empty_str_at(tc, "id") {
                        entry.id = id.to_string();
                    }
                    if let Some(kind) = non_empty_str_at(tc, "type") {
                        entry.kind = kind.to_string();
                    }
                    if let Some(function) = tc.get("function").filter(|f| f.is_object()) {
                        if let Some(name) = non_empty_str_at(function, "name") {
                            entry.name.push_str(name);
                        }
                        if let Some(args) = non_empty_str_at(function, "arguments") {
                            entry.arguments.push_str(args);
                        }
                    }
                }
            }
        }
        if let Some(reason) = non_empty_str_at(choice, "finish_reason") {
            state.finish_reason = Some(reason.to_string());
        }
    }
}

fn finish_chat(state: ChatState) -> Value {
    let content = state.content_parts.concat();
    let reasoning = state.reasoning_parts.concat();
    let refusal = state.refusal_parts.concat();
    let mut message = Map::new();
    message.insert("role".to_string(), json!("assistant"));
    message.insert("content".to_string(), json!(content));
    if !reasoning.is_empty() {
        message.insert("reasoning_content".to_string(), json!(reasoning));
    }
    if !state.reasoning_details.is_empty() {
        message.insert(
            "reasoning_details".to_string(),
            Value::Array(state.reasoning_details),
        );
    }
    if !refusal.is_empty() {
        message.insert("refusal".to_string(), json!(refusal));
    }
    if !state.tool_calls.is_empty() {
        let calls: Vec<Value> = state
            .tool_calls
            .into_values()
            .map(|tc| {
                json!({
                    "id": tc.id,
                    "type": tc.kind,
                    "function": {"name": tc.name, "arguments": tc.arguments}
                })
            })
            .collect();
        message.insert("tool_calls".to_string(), Value::Array(calls));
    }
    let finish_reason = state.finish_reason.unwrap_or_else(|| "stop".to_string());
    let mut result = json!({
        "id": state.id,
        "object": "chat.completion",
        "created": state.created,
        "model": state.model,
        "choices": [{
            "index": 0,
            "message": Value::Object(message),
            "finish_reason": finish_reason
        }]
    });
    if let Some(usage) = state.usage {
        result["usage"] = usage;
    }
    result
}

pub async fn collect_chat(
    reader: &mut SseReader,
    retry_after: Option<u64>,
    fallback_model: &str,
) -> Result<Value, CollectError> {
    let now = now_secs();
    let mut state = ChatState {
        id: format!("chatcmpl-opencode-{now}"),
        created: now,
        model: fallback_model.to_string(),
        content_parts: Vec::new(),
        reasoning_parts: Vec::new(),
        reasoning_details: Vec::new(),
        refusal_parts: Vec::new(),
        tool_calls: BTreeMap::new(),
        finish_reason: None,
        usage: None,
    };
    loop {
        match reader.next_line().await {
            Ok(Some(line)) => {
                if let Some(payload) = parse_sse_line(&line) {
                    if let Some(err) = error_to_exception(&payload, retry_after) {
                        return Err(CollectError::Api(err));
                    }
                    accumulate_chat_chunk(&payload, &mut state);
                }
            }
            Ok(None) => break,
            Err(err) => return Err(CollectError::Stream(err.to_string())),
        }
    }
    Ok(finish_chat(state))
}

// ---------------------------------------------------------------------------
// Anthropic Messages accumulation
// ---------------------------------------------------------------------------

struct AnthropicState {
    message: Map<String, Value>,
    content: Vec<Value>,
    blocks: BTreeMap<i64, Map<String, Value>>,
    json_buffers: BTreeMap<i64, Vec<String>>,
    usage: Map<String, Value>,
    stop_reason: Option<Value>,
    text_parts: BTreeMap<i64, Vec<String>>,
    thinking_parts: BTreeMap<i64, Vec<String>>,
    signature_parts: BTreeMap<i64, Vec<String>>,
}

fn take_parts(state: &mut AnthropicState, field: &str, index: i64) -> Option<String> {
    let map = match field {
        "text" => &mut state.text_parts,
        "thinking" => &mut state.thinking_parts,
        "signature" => &mut state.signature_parts,
        _ => return None,
    };
    let parts = map.remove(&index)?;
    if parts.is_empty() {
        None
    } else {
        Some(parts.concat())
    }
}

fn join_anthropic_block_parts(
    block: &mut Map<String, Value>,
    state: &mut AnthropicState,
    index: i64,
) {
    for field in ["text", "thinking", "signature"] {
        if let Some(parts) = take_parts(state, field, index) {
            let existing = block
                .get(field)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            block.insert(
                field.to_string(),
                Value::String(format!("{existing}{parts}")),
            );
        }
    }
}

fn accumulate_anthropic_event(payload: &Value, state: &mut AnthropicState) {
    let event_type = payload.get("type").and_then(Value::as_str).unwrap_or("");
    let index_of = |p: &Value| p.get("index").and_then(Value::as_i64).unwrap_or(0);
    match event_type {
        "message_start" => {
            if let Some(message) = payload.get("message").and_then(Value::as_object) {
                state.message = message.clone();
                state.content = message
                    .get("content")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                state.usage = message
                    .get("usage")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
            }
        }
        "content_block_start" => {
            let index = index_of(payload);
            if let Some(block) = payload.get("content_block").and_then(Value::as_object) {
                state.blocks.insert(index, block.clone());
                state.json_buffers.insert(index, Vec::new());
            }
        }
        "content_block_delta" => {
            let index = index_of(payload);
            let Some(delta) = payload.get("delta").and_then(Value::as_object) else {
                return;
            };
            if !state.blocks.contains_key(&index) {
                return;
            }
            let delta_type = delta.get("type").and_then(Value::as_str).unwrap_or("");
            match delta_type {
                "text_delta" => {
                    state.text_parts.entry(index).or_default().push(
                        str_at(payload.get("delta").unwrap(), "text")
                            .unwrap_or("")
                            .to_string(),
                    );
                }
                "input_json_delta" => {
                    state.json_buffers.entry(index).or_default().push(
                        str_at(payload.get("delta").unwrap(), "partial_json")
                            .unwrap_or("")
                            .to_string(),
                    );
                }
                "thinking_delta" => {
                    state.thinking_parts.entry(index).or_default().push(
                        str_at(payload.get("delta").unwrap(), "thinking")
                            .unwrap_or("")
                            .to_string(),
                    );
                }
                "signature_delta" => {
                    state.signature_parts.entry(index).or_default().push(
                        str_at(payload.get("delta").unwrap(), "signature")
                            .unwrap_or("")
                            .to_string(),
                    );
                }
                "citations_delta" => {
                    if let Some(citation) = payload
                        .get("delta")
                        .and_then(|d| d.get("citation"))
                        .filter(|c| !c.is_null())
                        && let Some(block) = state.blocks.get_mut(&index)
                    {
                        let citations = block
                            .entry("citations".to_string())
                            .or_insert_with(|| Value::Array(Vec::new()));
                        if let Value::Array(items) = citations {
                            items.push(citation.clone());
                        }
                    }
                }
                _ => {}
            }
        }
        "content_block_stop" => {
            let index = index_of(payload);
            let buffer = state
                .json_buffers
                .get(&index)
                .map(|parts| parts.concat())
                .unwrap_or_default();
            if let Some(mut block) = state.blocks.remove(&index) {
                join_anthropic_block_parts(&mut block, state, index);
                let is_tool_use = block.get("type").and_then(Value::as_str) == Some("tool_use");
                if is_tool_use && !buffer.is_empty() {
                    let input =
                        serde_json::from_str::<Value>(&buffer).unwrap_or_else(|_| json!({}));
                    block.insert("input".to_string(), input);
                }
                state.blocks.insert(index, block);
            }
        }
        "message_delta" => {
            if let Some(delta) = payload.get("delta").and_then(Value::as_object)
                && let Some(stop_reason) = delta.get("stop_reason").filter(|v| is_truthy(v))
            {
                state.stop_reason = Some(stop_reason.clone());
            }
            if let Some(usage) = payload.get("usage").and_then(Value::as_object) {
                for (k, v) in usage {
                    state.usage.insert(k.clone(), v.clone());
                }
            }
        }
        "message_stop" => {}
        _ => {}
    }
}

fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

pub async fn collect_anthropic(
    reader: &mut SseReader,
    retry_after: Option<u64>,
    fallback_model: &str,
) -> Result<Value, CollectError> {
    let mut state = AnthropicState {
        message: Map::new(),
        content: Vec::new(),
        blocks: BTreeMap::new(),
        json_buffers: BTreeMap::new(),
        usage: Map::new(),
        stop_reason: None,
        text_parts: BTreeMap::new(),
        thinking_parts: BTreeMap::new(),
        signature_parts: BTreeMap::new(),
    };
    loop {
        match reader.next_line().await {
            Ok(Some(line)) => {
                if let Some(payload) = parse_sse_line(&line) {
                    if let Some(err) = error_to_exception(&payload, retry_after) {
                        return Err(CollectError::Api(err));
                    }
                    accumulate_anthropic_event(&payload, &mut state);
                }
            }
            Ok(None) => break,
            Err(err) => return Err(CollectError::Stream(err.to_string())),
        }
    }

    // Blocks whose stop event never arrived (truncated stream) still get joined.
    let indices: Vec<i64> = state.blocks.keys().copied().collect();
    for index in indices {
        if let Some(mut block) = state.blocks.remove(&index) {
            join_anthropic_block_parts(&mut block, &mut state, index);
            state.blocks.insert(index, block);
        }
    }

    let base = state.message;
    let mut content: Vec<Value> = state.blocks.into_values().map(Value::Object).collect();
    if content.is_empty() {
        content = state.content;
    }
    let id = base
        .get("id")
        .and_then(Value::as_str)
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("msg_opencode_{}", now_secs()));
    let model = base
        .get("model")
        .and_then(Value::as_str)
        .map(|s| s.to_string())
        .unwrap_or_else(|| fallback_model.to_string());
    let stop_reason = state
        .stop_reason
        .or_else(|| base.get("stop_reason").cloned())
        .unwrap_or(Value::Null);
    let stop_sequence = base.get("stop_sequence").cloned().unwrap_or(Value::Null);
    let usage = if !state.usage.is_empty() {
        Value::Object(state.usage)
    } else {
        base.get("usage").cloned().unwrap_or(json!({}))
    };
    Ok(json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": content,
        "stop_reason": stop_reason,
        "stop_sequence": stop_sequence,
        "usage": usage
    }))
}

// ---------------------------------------------------------------------------
// OpenAI Responses API accumulation
// ---------------------------------------------------------------------------

pub async fn collect_responses(
    reader: &mut SseReader,
    retry_after: Option<u64>,
    fallback_model: &str,
) -> Result<Value, CollectError> {
    let mut text_parts: Vec<String> = Vec::new();
    let mut output_items: Vec<Value> = Vec::new();
    let mut response_object: Option<Value> = None;
    let created_at = now_secs();

    loop {
        match reader.next_line().await {
            Ok(Some(line)) => {
                let Some(payload) = parse_sse_line(&line) else {
                    continue;
                };
                if let Some(err) = error_to_exception(&payload, retry_after) {
                    return Err(CollectError::Api(err));
                }
                match payload.get("type").and_then(Value::as_str).unwrap_or("") {
                    "response.output_text.delta" => {
                        if let Some(delta) = payload.get("delta").and_then(Value::as_str) {
                            text_parts.push(delta.to_string());
                        }
                    }
                    "response.output_item.done" => {
                        if let Some(item) = payload.get("item").filter(|i| i.is_object()) {
                            output_items.push(item.clone());
                        }
                    }
                    "response.completed" => {
                        if let Some(response) = payload.get("response").filter(|r| r.is_object()) {
                            response_object = Some(response.clone());
                        }
                    }
                    _ => {}
                }
            }
            Ok(None) => break,
            Err(err) => return Err(CollectError::Stream(err.to_string())),
        }
    }

    if let Some(response) = response_object {
        return Ok(response);
    }
    let text = text_parts.concat();
    let output = if !output_items.is_empty() {
        output_items
    } else {
        vec![json!({
            "type": "message",
            "role": "assistant",
            "content": [{"type": "output_text", "text": text}]
        })]
    };
    let mut result = json!({
        "id": format!("resp_opencode_{created_at}"),
        "object": "response",
        "created_at": created_at,
        "status": "completed",
        "model": fallback_model,
        "output": output
    });
    if !text.is_empty() {
        result["output_text"] = Value::String(text);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_chat_state() -> ChatState {
        ChatState {
            id: "chatcmpl-test".to_string(),
            created: 0,
            model: "fallback-model".to_string(),
            content_parts: Vec::new(),
            reasoning_parts: Vec::new(),
            reasoning_details: Vec::new(),
            refusal_parts: Vec::new(),
            tool_calls: BTreeMap::new(),
            finish_reason: None,
            usage: None,
        }
    }

    fn empty_anthropic_state() -> AnthropicState {
        AnthropicState {
            message: Map::new(),
            content: Vec::new(),
            blocks: BTreeMap::new(),
            json_buffers: BTreeMap::new(),
            usage: Map::new(),
            stop_reason: None,
            text_parts: BTreeMap::new(),
            thinking_parts: BTreeMap::new(),
            signature_parts: BTreeMap::new(),
        }
    }

    #[test]
    fn sse_line_parsing_skips_comments_and_non_objects() {
        let parsed = parse_sse_line(b"data: {\"id\":\"abc\",\"n\":1}").expect("data line");
        assert_eq!(parsed["id"], "abc");
        let plain = parse_sse_line(b"  {\"type\":\"ping\"}  ").expect("plain json line");
        assert_eq!(plain["type"], "ping");
        assert!(parse_sse_line(b"[DONE]").is_none());
        assert!(parse_sse_line(b"data: [DONE]").is_none());
        assert!(parse_sse_line(b": keep-alive").is_none());
        assert!(parse_sse_line(b"").is_none());
        assert!(parse_sse_line(b"data: not-json").is_none());
        assert!(parse_sse_line(b"data: [1,2,3]").is_none());
    }

    #[test]
    fn chat_chunks_accumulate_into_one_completion() {
        let mut state = empty_chat_state();
        accumulate_chat_chunk(
            &json!({
                "id": "chatcmpl-1",
                "created": 1700000000,
                "model": "big-pickle",
                "choices": [{"delta": {"content": "Hel", "reasoning_content": "think"}}]
            }),
            &mut state,
        );
        accumulate_chat_chunk(
            &json!({
                "choices": [{
                    "delta": {
                        "content": "lo",
                        "tool_calls": [{
                            "index": 0,
                            "id": "call_1",
                            "type": "function",
                            "function": {"name": "bash", "arguments": "{\"cmd\":"}
                        }]
                    }
                }]
            }),
            &mut state,
        );
        accumulate_chat_chunk(
            &json!({
                "choices": [{
                    "delta": {
                        "tool_calls": [{
                            "index": 0,
                            "function": {"arguments": "\"ls\"}"}
                        }]
                    },
                    "finish_reason": "tool_calls"
                }],
                "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
            }),
            &mut state,
        );

        let result = finish_chat(state);
        assert_eq!(result["object"], "chat.completion");
        assert_eq!(result["id"], "chatcmpl-1");
        assert_eq!(result["created"], 1700000000);
        assert_eq!(result["model"], "big-pickle");
        assert_eq!(result["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(result["choices"][0]["message"]["content"], "Hello");
        assert_eq!(
            result["choices"][0]["message"]["reasoning_content"],
            "think"
        );
        assert_eq!(
            result["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
            "bash"
        );
        assert_eq!(
            result["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"],
            "{\"cmd\":\"ls\"}"
        );
        assert_eq!(result["usage"]["total_tokens"], 15);
    }

    #[test]
    fn finish_chat_defaults_when_no_content_arrived() {
        let mut state = empty_chat_state();
        state.created = 123;
        let result = finish_chat(state);
        assert_eq!(result["choices"][0]["finish_reason"], "stop");
        assert_eq!(result["choices"][0]["message"]["content"], "");
        assert!(result.get("usage").is_none());
    }

    #[test]
    fn anthropic_events_accumulate_text_thinking_and_tool_input() {
        let mut state = empty_anthropic_state();
        accumulate_anthropic_event(
            &json!({
                "type": "message_start",
                "message": {"id": "msg_1", "model": "claude-x", "usage": {"input_tokens": 10}}
            }),
            &mut state,
        );
        accumulate_anthropic_event(
            &json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
            &mut state,
        );
        accumulate_anthropic_event(
            &json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Hi"}}),
            &mut state,
        );
        accumulate_anthropic_event(
            &json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": " there"}}),
            &mut state,
        );
        accumulate_anthropic_event(
            &json!({"type": "content_block_stop", "index": 0}),
            &mut state,
        );

        accumulate_anthropic_event(
            &json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "toolu_1", "name": "bash", "input": {}}}),
            &mut state,
        );
        accumulate_anthropic_event(
            &json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "{\"cmd\":"}}),
            &mut state,
        );
        accumulate_anthropic_event(
            &json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "\"ls\"}"}}),
            &mut state,
        );
        accumulate_anthropic_event(
            &json!({"type": "content_block_stop", "index": 1}),
            &mut state,
        );
        accumulate_anthropic_event(
            &json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 7}}),
            &mut state,
        );

        assert_eq!(state.message["id"], "msg_1");
        assert_eq!(state.blocks[&0]["text"], "Hi there");
        assert_eq!(state.blocks[&1]["input"]["cmd"], "ls");
        assert_eq!(state.stop_reason, Some(json!("tool_use")));
        assert_eq!(state.usage["output_tokens"], 7);
    }

    #[test]
    fn anthropic_deltas_before_block_start_are_ignored() {
        let mut state = empty_anthropic_state();
        accumulate_anthropic_event(
            &json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "orphan"}}),
            &mut state,
        );
        assert!(state.blocks.is_empty());
        assert!(state.text_parts.is_empty());
    }
}
