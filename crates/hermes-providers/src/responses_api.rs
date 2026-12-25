//! OpenAI Responses API transport (`api_mode = "codex_responses"`).
//! Used by OpenAI Codex, xAI (Grok), Meta Model API, and Ramp Router.
//! Mirrored from `agent/transports/codex.py` & `agent/codex_responses_adapter.py`:
//! - Reserved tool name aliasing (`web_search` -> `hermes_web_search`, `tool_search` -> `hermes_tool_search`)
//! - Bounded `prompt_cache_key` (<= 64 chars, SHA-256 `pck_<24hex>` fallback) + cron session scope
//! - Opaque `reasoning` item replay (`codex_reasoning_items`)
//! - SSE parsing (`response.output_text.delta`, `response.reasoning_summary_text.delta`,
//!   `response.output_item.added/done`, `response.function_call_arguments.delta`,
//!   `response.completed`, `response.incomplete`, standalone `type: "error"` frames)

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use eventsource_stream::Eventsource;
use futures::{StreamExt, stream};
use hermes_types::wire::{
    ApiMode, FinishReason, MessageContent, ReasoningEffort, Role, StreamEvent, TokenUsage,
    ToolDefinition,
};
use regex::Regex;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::auth::CredentialPool;
use crate::{
    CompletionRequest, ProviderError, ProviderResult, ProviderTransport, TransportStream,
    build_http_client,
};

static CRON_SESSION_ID_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"^(cron_.+)_\d{8}_\d{6}$").expect("valid static cron session regex")
});

const RESERVED_TOOL_NAMES: &[&str] = &["web_search", "tool_search", "clock"];

/// Normalize a physical session_id into a stable logical cache scope
/// (strips per-fire timestamp from `cron_<job_id>_YYYYMMDD_HHMMSS`).
pub fn cache_scope_from_session_id(session_id: &str) -> String {
    if let Some(caps) = CRON_SESSION_ID_RE.captures(session_id)
        && let Some(m) = caps.get(1)
    {
        return m.as_str().to_owned();
    }
    session_id.to_owned()
}

/// Bound `prompt_cache_key` to <= 64 chars (`pck_<24hex>` SHA-256 fallback).
pub fn bounded_prompt_cache_key(value: &str) -> Option<String> {
    let key = value.trim();
    if key.is_empty() {
        return None;
    }
    if key.len() <= 64 {
        return Some(key.to_owned());
    }
    let digest = hex::encode(Sha256::digest(key.as_bytes()));
    Some(format!("pck_{}", &digest[..24]))
}

/// Alias provider-reserved tool names (`hermes_<name>`) and return `(rewritten, {alias -> orig})`.
pub fn alias_reserved_tools(
    tools: &[ToolDefinition],
    reserved: &[&str],
) -> (Vec<ToolDefinition>, HashMap<String, String>) {
    let mut taken: HashSet<String> = tools.iter().map(|t| t.name.clone()).collect();
    let mut alias_map = HashMap::new();
    let mut rewritten = Vec::with_capacity(tools.len());

    for tool in tools {
        if !reserved.contains(&tool.name.as_str()) {
            rewritten.push(tool.clone());
            continue;
        }
        let base = format!("hermes_{}", tool.name);
        let mut alias = base.clone();
        let mut suffix = 2usize;
        while taken.contains(&alias) {
            alias = format!("{base}_{suffix}");
            suffix += 1;
        }
        taken.insert(alias.clone());
        alias_map.insert(alias.clone(), tool.name.clone());
        let mut t = tool.clone();
        t.name = alias;
        rewritten.push(t);
    }

    (rewritten, alias_map)
}

/// Configuration for `ResponsesApiTransport`.
#[derive(Debug, Clone)]
pub struct ResponsesApiConfig {
    pub base_url: String,
    pub credentials: Option<Arc<CredentialPool>>,
    pub default_headers: BTreeMap<String, String>,
    pub alias_reserved: bool,
}

impl ResponsesApiConfig {
    pub fn new(base_url: impl Into<String>, api_key: Option<String>) -> Self {
        let credentials = api_key
            .filter(|k| !k.trim().is_empty())
            .map(|k| Arc::new(CredentialPool::from_single(k)));
        Self {
            base_url: base_url.into(),
            credentials,
            default_headers: BTreeMap::new(),
            alias_reserved: true,
        }
    }
}

/// OpenAI Responses API transport (`codex_responses`).
pub struct ResponsesApiTransport {
    config: ResponsesApiConfig,
    client: reqwest::Client,
}

impl ResponsesApiTransport {
    pub fn new(config: ResponsesApiConfig) -> ProviderResult<Self> {
        let client = build_http_client(Some(&config.base_url), None)?;
        Ok(Self { config, client })
    }

    fn endpoint(&self) -> String {
        let base = self.config.base_url.trim_end_matches('/');
        if base.ends_with("/responses") {
            base.to_owned()
        } else {
            format!("{base}/responses")
        }
    }

    fn build_headers(
        &self,
        req: &CompletionRequest,
    ) -> ProviderResult<(HeaderMap, Option<String>)> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

        let mut active_key = None;
        if let Some(ref pool) = self.config.credentials {
            let key = pool.acquire()?;
            let val = HeaderValue::from_str(&format!("Bearer {}", key.as_str()))
                .map_err(|e| ProviderError::Auth(format!("invalid bearer header: {e}")))?;
            headers.insert(AUTHORIZATION, val);
            active_key = Some(key.as_str().to_owned());
        }

        for (k, v) in self
            .config
            .default_headers
            .iter()
            .chain(req.extra_headers.iter())
        {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                headers.insert(name, val);
            }
        }
        Ok((headers, active_key))
    }

    fn build_body(&self, req: &CompletionRequest) -> (Value, HashMap<String, String>) {
        let mut instructions_parts = Vec::new();
        let mut input_items = Vec::new();

        for msg in &req.messages {
            match msg.role {
                Role::System | Role::Developer => {
                    if let Some(ref c) = msg.content {
                        let t = c.as_text();
                        if !t.is_empty() {
                            instructions_parts.push(t);
                        }
                    }
                }
                Role::User => {
                    let t = msg
                        .content
                        .as_ref()
                        .map(MessageContent::as_text)
                        .unwrap_or_default();
                    input_items.push(json!({
                        "type": "message",
                        "role": "user",
                        "content": [{ "type": "input_text", "text": t }]
                    }));
                }
                Role::Assistant => {
                    // Replay opaque reasoning items first
                    if let Some(Value::Array(items)) = &msg.codex_reasoning_items {
                        for item in items {
                            input_items.push(item.clone());
                        }
                    }
                    if let Some(ref c) = msg.content {
                        let t = c.as_text();
                        if !t.is_empty() {
                            input_items.push(json!({
                                "type": "message",
                                "role": "assistant",
                                "content": [{ "type": "output_text", "text": t }]
                            }));
                        }
                    }
                    if let Some(ref tcs) = msg.tool_calls {
                        for tc in tcs {
                            input_items.push(json!({
                                "type": "function_call",
                                "call_id": tc.id,
                                "name": tc.function.name,
                                "arguments": tc.function.arguments,
                            }));
                        }
                    }
                }
                Role::Tool => {
                    let call_id = msg.tool_call_id.clone().unwrap_or_default();
                    let output = msg
                        .content
                        .as_ref()
                        .map(MessageContent::as_text)
                        .unwrap_or_default();
                    input_items.push(json!({
                        "type": "function_call_output",
                        "call_id": call_id,
                        "output": output,
                    }));
                }
            }
        }

        let (tools, alias_map) = if self.config.alias_reserved {
            alias_reserved_tools(&req.tools, RESERVED_TOOL_NAMES)
        } else {
            (req.tools.clone(), HashMap::new())
        };

        let mut body = Map::new();
        body.insert("model".to_string(), Value::String(req.model.clone()));
        body.insert("input".to_string(), Value::Array(input_items));
        body.insert("stream".to_string(), Value::Bool(req.stream));
        if !instructions_parts.is_empty() {
            body.insert(
                "instructions".to_string(),
                Value::String(instructions_parts.join("\n\n")),
            );
        }
        if !tools.is_empty() {
            let wire_tools: Vec<Value> = tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    })
                })
                .collect();
            body.insert("tools".to_string(), Value::Array(wire_tools));
        }
        if let Some(max_tokens) = req.max_tokens {
            body.insert("max_output_tokens".to_string(), json!(max_tokens));
        }
        if let Some(effort) = req.reasoning_effort
            && effort != ReasoningEffort::None
        {
            body.insert(
                "reasoning".to_string(),
                json!({ "effort": effort.as_str() }),
            );
        }
        if let Some(ref sid) = req.session_id {
            let scope = cache_scope_from_session_id(sid);
            if let Some(pck) = bounded_prompt_cache_key(&scope) {
                body.insert("prompt_cache_key".to_string(), Value::String(pck));
            }
        }
        for (k, v) in &req.extra_body {
            body.insert(k.clone(), v.clone());
        }

        (Value::Object(body), alias_map)
    }
}

#[async_trait]
impl ProviderTransport for ResponsesApiTransport {
    fn api_mode(&self) -> ApiMode {
        ApiMode::CodexResponses
    }

    async fn stream(
        &self,
        request: CompletionRequest,
        cancel: CancellationToken,
    ) -> ProviderResult<TransportStream> {
        let (headers, active_key) = self.build_headers(&request)?;
        let (body, alias_map) = self.build_body(&request);
        let url = self.endpoint();
        let is_streaming = request.stream;

        let mut req_builder = self.client.post(&url).headers(headers).json(&body);
        if let Some(timeout) = request.timeout {
            req_builder = req_builder.timeout(timeout);
        }

        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
            res = req_builder.send() => res?,
        };

        let status = response.status();
        if !status.is_success() {
            let code = status.as_u16();
            let text = response.text().await.unwrap_or_default();
            if let (Some(pool), Some(key)) = (&self.config.credentials, &active_key)
                && (code == 429 || code == 401)
            {
                pool.mark_failed(key, std::time::Duration::from_secs(60));
            }
            return Err(ProviderError::Http {
                status: code,
                message: text,
                retryable: code == 429 || code >= 500,
            });
        }
        if let (Some(pool), Some(key)) = (&self.config.credentials, &active_key) {
            pool.mark_success(key);
        }

        if !is_streaming {
            let payload: Value = tokio::select! {
                _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
                res = response.json() => res?,
            };
            let events = parse_nonstream_responses(&payload, &alias_map);
            return Ok(Box::pin(stream::iter(events.into_iter().map(Ok))));
        }

        let byte_stream = response.bytes_stream().eventsource();
        let state = ResponsesSseState {
            alias_map,
            slot_by_item_id: HashMap::new(),
            next_slot: 0,
            saw_tool_call: false,
        };

        let out_stream = stream::unfold(
            (byte_stream, cancel, state, VecDeque::new(), false),
            |(mut es, cancel, mut st, mut queue, mut finished)| async move {
                loop {
                    if let Some(ev) = queue.pop_front() {
                        return Some((ev, (es, cancel, st, queue, finished)));
                    }
                    if finished {
                        return None;
                    }
                    let next_item = tokio::select! {
                        _ = cancel.cancelled() => {
                            finished = true;
                            return Some((Err(ProviderError::Cancelled), (es, cancel, st, queue, finished)));
                        }
                        item = es.next() => item,
                    };
                    match next_item {
                        None => return None,
                        Some(Err(e)) => {
                            finished = true;
                            return Some((
                                Err(ProviderError::StreamParse(e.to_string())),
                                (es, cancel, st, queue, finished),
                            ));
                        }
                        Some(Ok(sse)) => {
                            let data = sse.data.trim();
                            if data.is_empty() || data == "[DONE]" {
                                if data == "[DONE]" {
                                    finished = true;
                                }
                                continue;
                            }
                            match serde_json::from_str::<Value>(data) {
                                Ok(chunk) => {
                                    let ev_type = chunk
                                        .get("type")
                                        .and_then(Value::as_str)
                                        .unwrap_or(sse.event.as_str());
                                    for ev in st.handle_event(ev_type, &chunk) {
                                        if matches!(ev, StreamEvent::Done { .. }) {
                                            finished = true;
                                        }
                                        queue.push_back(Ok(ev));
                                    }
                                }
                                Err(e) => {
                                    queue.push_back(Err(ProviderError::StreamParse(format!(
                                        "invalid Responses SSE JSON: {e}"
                                    ))));
                                }
                            }
                        }
                    }
                }
            },
        );

        Ok(Box::pin(out_stream))
    }
}

struct ResponsesSseState {
    alias_map: HashMap<String, String>,
    slot_by_item_id: HashMap<String, usize>,
    next_slot: usize,
    saw_tool_call: bool,
}

impl ResponsesSseState {
    fn unalias(&self, name: &str) -> String {
        self.alias_map
            .get(name)
            .cloned()
            .unwrap_or_else(|| name.to_owned())
    }

    fn handle_event(&mut self, ev_type: &str, chunk: &Value) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        match ev_type {
            "response.output_text.delta" => {
                if let Some(delta) = chunk.get("delta").and_then(Value::as_str) {
                    out.push(StreamEvent::TextDelta {
                        text: delta.to_owned(),
                    });
                }
            }
            "response.reasoning_summary_text.delta" => {
                if let Some(delta) = chunk.get("delta").and_then(Value::as_str) {
                    out.push(StreamEvent::ReasoningDelta {
                        text: delta.to_owned(),
                    });
                }
            }
            "response.output_item.added" => {
                if let Some(item) = chunk.get("item")
                    && item.get("type").and_then(Value::as_str) == Some("function_call")
                {
                    let slot = self.next_slot;
                    self.next_slot += 1;
                    self.saw_tool_call = true;
                    if let Some(item_id) = item.get("id").and_then(Value::as_str) {
                        self.slot_by_item_id.insert(item_id.to_owned(), slot);
                    }
                    let call_id = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned);
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .map(|n| self.unalias(n));
                    out.push(StreamEvent::ToolCallDelta {
                        index: slot,
                        id: call_id,
                        name,
                        arguments_delta: String::new(),
                        thought_signature: None,
                    });
                }
            }
            "response.function_call_arguments.delta" => {
                let item_id = chunk.get("item_id").and_then(Value::as_str).unwrap_or("");
                let slot = self
                    .slot_by_item_id
                    .get(item_id)
                    .copied()
                    .unwrap_or(self.next_slot.saturating_sub(1));
                if let Some(delta) = chunk.get("delta").and_then(Value::as_str) {
                    out.push(StreamEvent::ToolCallDelta {
                        index: slot,
                        id: None,
                        name: None,
                        arguments_delta: delta.to_owned(),
                        thought_signature: None,
                    });
                }
            }
            "response.output_item.done" => {
                if let Some(item) = chunk.get("item")
                    && item.get("type").and_then(Value::as_str) == Some("reasoning")
                {
                    out.push(StreamEvent::ReasoningItem { item: item.clone() });
                }
            }
            "response.completed" | "response.incomplete" => {
                let resp = chunk.get("response").unwrap_or(chunk);
                let usage = parse_responses_usage(resp);
                let status = resp.get("status").and_then(Value::as_str).unwrap_or(
                    if ev_type == "response.incomplete" {
                        "incomplete"
                    } else {
                        "completed"
                    },
                );
                let fr = if status == "incomplete" && self.saw_tool_call {
                    FinishReason::Length
                } else if self.saw_tool_call && status == "completed" {
                    FinishReason::ToolCalls
                } else {
                    FinishReason::from_provider_reason(status, ApiMode::CodexResponses)
                };
                out.push(StreamEvent::Done {
                    finish_reason: fr,
                    usage,
                });
            }
            "error" | "response.failed" => {
                let msg = chunk
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .or_else(|| chunk.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("Responses API stream error")
                    .to_owned();
                out.push(StreamEvent::Error {
                    message: msg,
                    retryable: true,
                });
            }
            _ => {}
        }
        out
    }
}

fn parse_responses_usage(resp: &Value) -> Option<TokenUsage> {
    let u = resp.get("usage")?.as_object()?;
    Some(TokenUsage {
        input_tokens: u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
        output_tokens: u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
        cache_read_tokens: u
            .get("input_tokens_details")
            .and_then(|d| d.get("cached_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cache_write_tokens: 0,
        reasoning_tokens: u
            .get("output_tokens_details")
            .and_then(|d| d.get("reasoning_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0),
    })
}

fn parse_nonstream_responses(
    payload: &Value,
    alias_map: &HashMap<String, String>,
) -> Vec<StreamEvent> {
    let mut events = Vec::new();
    let mut slot = 0usize;
    let mut saw_tool_call = false;

    if let Some(output) = payload.get("output").and_then(Value::as_array) {
        for item in output {
            match item.get("type").and_then(Value::as_str) {
                Some("reasoning") => {
                    events.push(StreamEvent::ReasoningItem { item: item.clone() });
                }
                Some("message") => {
                    if let Some(parts) = item.get("content").and_then(Value::as_array) {
                        for part in parts {
                            if let Some(t) = part.get("text").and_then(Value::as_str) {
                                events.push(StreamEvent::TextDelta { text: t.to_owned() });
                            }
                        }
                    }
                }
                Some("function_call") => {
                    saw_tool_call = true;
                    let call_id = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned);
                    let raw_name = item.get("name").and_then(Value::as_str).unwrap_or("");
                    let name = alias_map
                        .get(raw_name)
                        .cloned()
                        .unwrap_or_else(|| raw_name.to_owned());
                    let args = item
                        .get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("{}")
                        .to_owned();
                    events.push(StreamEvent::ToolCallDelta {
                        index: slot,
                        id: call_id,
                        name: Some(name),
                        arguments_delta: args,
                        thought_signature: None,
                    });
                    slot += 1;
                }
                _ => {}
            }
        }
    }

    let status = payload
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("completed");
    let fr = if saw_tool_call && status == "completed" {
        FinishReason::ToolCalls
    } else {
        FinishReason::from_provider_reason(status, ApiMode::CodexResponses)
    };
    events.push(StreamEvent::Done {
        finish_reason: fr,
        usage: parse_responses_usage(payload),
    });
    events
}
