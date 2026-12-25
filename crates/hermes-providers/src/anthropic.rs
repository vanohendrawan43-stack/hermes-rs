//! Anthropic Messages API transport (`api_mode = "anthropic_messages"`).
//! Mirrored from `agent/transports/anthropic.py` & `agent/anthropic_adapter.py`:
//! - Auto-detects `sk-ant-oat01...` OAuth tokens vs literal `x-api-key`
//! - Replays signed `thinking` and `redacted_thinking` blocks in exact order
//! - Attaches `cache_control: {"type": "ephemeral"}` on system & last user block
//! - Unprefixes OAuth `mcp__` tool names on response
//! - Full SSE streaming (`message_start`, `content_block_start/delta`, `message_delta`)

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use async_trait::async_trait;
use eventsource_stream::Eventsource;
use futures::{StreamExt, stream};
use hermes_types::wire::{
    ApiMode, FinishReason, Message, MessageContent, ReasoningEffort, Role, StreamEvent, TokenUsage,
    ToolDefinition,
};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::auth::{CredentialPool, is_anthropic_oauth_token};
use crate::{
    CompletionRequest, ProviderError, ProviderResult, ProviderTransport, TransportStream,
    build_http_client,
};

const ANTHROPIC_VERSION: &str = "2023-06-01";
const OAUTH_BETA_HEADER: &str = "oauth-2025-04-20";
const DEFAULT_MAX_TOKENS: u32 = 16384;

/// Configuration for `AnthropicTransport`.
#[derive(Debug, Clone)]
pub struct AnthropicConfig {
    pub base_url: String,
    pub credentials: Arc<CredentialPool>,
    pub default_headers: BTreeMap<String, String>,
    pub prompt_caching: bool,
}

impl AnthropicConfig {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            credentials: Arc::new(CredentialPool::from_single(api_key)),
            default_headers: BTreeMap::new(),
            prompt_caching: true,
        }
    }
}

/// Anthropic Messages API transport.
pub struct AnthropicTransport {
    config: AnthropicConfig,
    client: reqwest::Client,
}

impl AnthropicTransport {
    pub fn new(config: AnthropicConfig) -> ProviderResult<Self> {
        let client = build_http_client(Some(&config.base_url), None)?;
        Ok(Self { config, client })
    }

    fn endpoint(&self) -> String {
        let base = self.config.base_url.trim_end_matches('/');
        if base.ends_with("/v1/messages") {
            base.to_owned()
        } else if base.ends_with("/v1") {
            format!("{base}/messages")
        } else {
            format!("{base}/v1/messages")
        }
    }

    fn build_headers(&self, req: &CompletionRequest) -> ProviderResult<(HeaderMap, String, bool)> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            HeaderName::from_static("anthropic-version"),
            HeaderValue::from_static(ANTHROPIC_VERSION),
        );

        let key = self.config.credentials.acquire()?;
        let is_oauth = is_anthropic_oauth_token(key.as_str());
        if is_oauth {
            let val = HeaderValue::from_str(&format!("Bearer {}", key.as_str()))
                .map_err(|e| ProviderError::Auth(format!("invalid oauth header: {e}")))?;
            headers.insert(AUTHORIZATION, val);
            headers.insert(
                HeaderName::from_static("anthropic-beta"),
                HeaderValue::from_static(OAUTH_BETA_HEADER),
            );
        } else {
            let val = HeaderValue::from_str(key.as_str())
                .map_err(|e| ProviderError::Auth(format!("invalid x-api-key header: {e}")))?;
            headers.insert(HeaderName::from_static("x-api-key"), val);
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

        Ok((headers, key.as_str().to_owned(), is_oauth))
    }

    fn build_body(&self, req: &CompletionRequest) -> Value {
        let (system_blocks, messages) =
            convert_messages_to_anthropic(&req.messages, self.config.prompt_caching);
        let mut body = Map::new();
        body.insert("model".to_string(), Value::String(req.model.clone()));
        let thinking_budget = req.reasoning_effort.and_then(|effort| match effort {
            ReasoningEffort::None => None,
            ReasoningEffort::Minimal | ReasoningEffort::Low => Some(2048u32),
            ReasoningEffort::Medium => Some(8192),
            ReasoningEffort::High => Some(16384),
            ReasoningEffort::Xhigh
            | ReasoningEffort::Max
            | ReasoningEffort::Ultra
            | ReasoningEffort::Persistent => Some(32768),
        });

        let mut max_tokens = req.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);
        if let Some(budget) = thinking_budget {
            // Anthropic requires max_tokens > budget_tokens and forbids temperature when thinking is enabled.
            max_tokens = max_tokens.max(budget.saturating_add(4096));
            body.insert(
                "thinking".to_string(),
                json!({ "type": "enabled", "budget_tokens": budget }),
            );
        } else if let Some(temp) = req.temperature {
            body.insert("temperature".to_string(), json!(temp));
        }
        body.insert("max_tokens".to_string(), json!(max_tokens));
        body.insert("messages".to_string(), Value::Array(messages));
        body.insert("stream".to_string(), Value::Bool(req.stream));

        if !system_blocks.is_empty() {
            body.insert("system".to_string(), Value::Array(system_blocks));
        }
        if !req.tools.is_empty() {
            let tools: Vec<Value> = req.tools.iter().map(convert_tool_to_anthropic).collect();
            body.insert("tools".to_string(), Value::Array(tools));
        }
        for (k, v) in &req.extra_body {
            body.insert(k.clone(), v.clone());
        }
        Value::Object(body)
    }
}

#[async_trait]
impl ProviderTransport for AnthropicTransport {
    fn api_mode(&self) -> ApiMode {
        ApiMode::AnthropicMessages
    }

    async fn stream(
        &self,
        request: CompletionRequest,
        cancel: CancellationToken,
    ) -> ProviderResult<TransportStream> {
        let (headers, active_key, is_oauth) = self.build_headers(&request)?;
        let offered_tools: Vec<String> = request.tools.iter().map(|t| t.name.clone()).collect();
        let body = self.build_body(&request);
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
            if code == 429 || code == 401 {
                self.config
                    .credentials
                    .mark_failed(&active_key, std::time::Duration::from_secs(60));
            }
            return Err(ProviderError::Http {
                status: code,
                message: text,
                retryable: code == 429 || code >= 500 || code == 529,
            });
        }
        self.config.credentials.mark_success(&active_key);

        if !is_streaming {
            let payload: Value = tokio::select! {
                _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
                res = response.json() => res?,
            };
            let events = parse_nonstream_anthropic(&payload, is_oauth, &offered_tools);
            return Ok(Box::pin(stream::iter(events.into_iter().map(Ok))));
        }

        let byte_stream = response.bytes_stream().eventsource();
        let state = AnthropicSseState {
            is_oauth,
            offered_tools,
            tool_slot_by_block: BTreeMap::new(),
            next_tool_slot: 0,
            usage: TokenUsage::default(),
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
                            if data.is_empty() {
                                continue;
                            }
                            match serde_json::from_str::<Value>(data) {
                                Ok(chunk) => {
                                    let ev_type = if sse.event.is_empty() {
                                        chunk.get("type").and_then(Value::as_str).unwrap_or("")
                                    } else {
                                        sse.event.as_str()
                                    };
                                    for ev in st.handle_event(ev_type, &chunk) {
                                        if matches!(ev, StreamEvent::Done { .. }) {
                                            finished = true;
                                        }
                                        queue.push_back(Ok(ev));
                                    }
                                }
                                Err(e) => {
                                    queue.push_back(Err(ProviderError::StreamParse(format!(
                                        "invalid Anthropic SSE JSON: {e}"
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

struct AnthropicSseState {
    is_oauth: bool,
    offered_tools: Vec<String>,
    tool_slot_by_block: BTreeMap<usize, usize>,
    next_tool_slot: usize,
    usage: TokenUsage,
}

impl AnthropicSseState {
    fn handle_event(&mut self, ev_type: &str, chunk: &Value) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        match ev_type {
            "message_start" => {
                if let Some(u) = chunk.get("message").and_then(|m| m.get("usage")) {
                    self.usage.input_tokens =
                        u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                    self.usage.cache_read_tokens = u
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    self.usage.cache_write_tokens = u
                        .get("cache_creation_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                }
            }
            "content_block_start" => {
                let block_idx = chunk.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(cb) = chunk.get("content_block") {
                    match cb.get("type").and_then(Value::as_str) {
                        Some("tool_use") => {
                            let slot = self.next_tool_slot;
                            self.next_tool_slot += 1;
                            self.tool_slot_by_block.insert(block_idx, slot);
                            let id = cb.get("id").and_then(Value::as_str).map(ToOwned::to_owned);
                            let raw_name = cb.get("name").and_then(Value::as_str).unwrap_or("");
                            let name = if self.is_oauth {
                                unprefix_oauth_tool_name(raw_name, &self.offered_tools)
                            } else {
                                raw_name.to_owned()
                            };
                            out.push(StreamEvent::ToolCallDelta {
                                index: slot,
                                id,
                                name: Some(name),
                                arguments_delta: String::new(),
                                thought_signature: None,
                            });
                        }
                        Some("redacted_thinking") => {
                            if let Some(data) = cb.get("data").and_then(Value::as_str) {
                                out.push(StreamEvent::RedactedThinking {
                                    data: data.to_owned(),
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            "content_block_delta" => {
                let block_idx = chunk.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(delta) = chunk.get("delta") {
                    match delta.get("type").and_then(Value::as_str) {
                        Some("text_delta") => {
                            if let Some(t) = delta.get("text").and_then(Value::as_str) {
                                out.push(StreamEvent::TextDelta { text: t.to_owned() });
                            }
                        }
                        Some("thinking_delta") => {
                            if let Some(t) = delta.get("thinking").and_then(Value::as_str) {
                                out.push(StreamEvent::ReasoningDelta { text: t.to_owned() });
                            }
                        }
                        Some("signature_delta") => {
                            if let Some(sig) = delta.get("signature").and_then(Value::as_str) {
                                out.push(StreamEvent::ThinkingSignatureDelta {
                                    signature: sig.to_owned(),
                                });
                            }
                        }
                        Some("input_json_delta") => {
                            if let Some(partial) = delta.get("partial_json").and_then(Value::as_str)
                                && let Some(&slot) = self.tool_slot_by_block.get(&block_idx)
                            {
                                out.push(StreamEvent::ToolCallDelta {
                                    index: slot,
                                    id: None,
                                    name: None,
                                    arguments_delta: partial.to_owned(),
                                    thought_signature: None,
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            "message_delta" => {
                if let Some(u) = chunk.get("usage")
                    && let Some(out_toks) = u.get("output_tokens").and_then(Value::as_u64)
                {
                    self.usage.output_tokens = out_toks;
                }
                if let Some(sr) = chunk
                    .get("delta")
                    .and_then(|d| d.get("stop_reason"))
                    .and_then(Value::as_str)
                {
                    out.push(StreamEvent::Done {
                        finish_reason: FinishReason::from_provider_reason(
                            sr,
                            ApiMode::AnthropicMessages,
                        ),
                        usage: Some(self.usage),
                    });
                }
            }
            "error" => {
                let msg = chunk
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("Anthropic stream error")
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

/// Convert canonical messages into Anthropic `(system_blocks, messages)` with
/// signed thinking block replay and optional prompt caching markers.
pub fn convert_messages_to_anthropic(
    messages: &[Message],
    prompt_caching: bool,
) -> (Vec<Value>, Vec<Value>) {
    let mut system_blocks = Vec::new();
    let mut out_messages: Vec<Value> = Vec::new();

    for msg in messages {
        match msg.role {
            Role::System | Role::Developer => {
                if let Some(ref c) = msg.content {
                    let text = c.as_text();
                    if !text.is_empty() {
                        system_blocks.push(json!({ "type": "text", "text": text }));
                    }
                }
            }
            Role::User => {
                let text = msg
                    .content
                    .as_ref()
                    .map(MessageContent::as_text)
                    .unwrap_or_default();
                out_messages.push(json!({
                    "role": "user",
                    "content": [{ "type": "text", "text": text }]
                }));
            }
            Role::Assistant => {
                let mut blocks = Vec::new();
                // Replay signed thinking / redacted_thinking blocks first (preserving order).
                if let Some(Value::Array(details)) = &msg.reasoning_details {
                    for d in details {
                        if let Some(ty) = d.get("type").and_then(Value::as_str)
                            && (ty == "thinking" || ty == "redacted_thinking")
                        {
                            blocks.push(d.clone());
                        }
                    }
                }
                if let Some(ref c) = msg.content {
                    let text = c.as_text();
                    if !text.is_empty() {
                        blocks.push(json!({ "type": "text", "text": text }));
                    }
                }
                if let Some(ref tcs) = msg.tool_calls {
                    for tc in tcs {
                        let input: Value = serde_json::from_str(&tc.function.arguments)
                            .unwrap_or_else(|_| json!({}));
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": tc.id,
                            "name": tc.function.name,
                            "input": input,
                        }));
                    }
                }
                if !blocks.is_empty() {
                    out_messages.push(json!({
                        "role": "assistant",
                        "content": blocks,
                    }));
                }
            }
            Role::Tool => {
                let tool_use_id = msg.tool_call_id.clone().unwrap_or_default();
                let text = msg
                    .content
                    .as_ref()
                    .map(MessageContent::as_text)
                    .unwrap_or_default();
                let block = json!({
                    "type": "tool_result",
                    "tool_use_id": tool_use_id,
                    "content": text,
                });
                // Coalesce consecutive tool results into a single user message as Anthropic requires.
                let merged = if let Some(last) = out_messages.last_mut()
                    && last.get("role").and_then(Value::as_str) == Some("user")
                    && let Some(arr) = last.get_mut("content").and_then(Value::as_array_mut)
                    && arr
                        .first()
                        .and_then(|b| b.get("type"))
                        .and_then(Value::as_str)
                        == Some("tool_result")
                {
                    arr.push(block.clone());
                    true
                } else {
                    false
                };
                if !merged {
                    out_messages.push(json!({
                        "role": "user",
                        "content": [block],
                    }));
                }
            }
        }
    }

    if prompt_caching {
        if let Some(last_sys) = system_blocks.last_mut()
            && let Some(obj) = last_sys.as_object_mut()
        {
            obj.insert("cache_control".to_string(), json!({ "type": "ephemeral" }));
        }
        if let Some(last_user) = out_messages
            .iter_mut()
            .rev()
            .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
            && let Some(arr) = last_user.get_mut("content").and_then(Value::as_array_mut)
            && let Some(last_block) = arr.last_mut()
            && let Some(obj) = last_block.as_object_mut()
        {
            obj.insert("cache_control".to_string(), json!({ "type": "ephemeral" }));
        }
    }

    (system_blocks, out_messages)
}

fn convert_tool_to_anthropic(tool: &ToolDefinition) -> Value {
    json!({
        "name": tool.name,
        "description": tool.description,
        "input_schema": tool.parameters,
    })
}

/// Reverse the OAuth-wire `mcp__` prefix back to the offered tool name.
/// Mirrors `agent/transports/anthropic.py::_unprefix_oauth_tool_name`.
pub fn unprefix_oauth_tool_name(name: &str, offered: &[String]) -> String {
    let Some(bare) = name.strip_prefix("mcp__") else {
        return name.to_owned();
    };
    let candidates = [name.to_owned(), format!("mcp_{bare}"), bare.to_owned()];
    for candidate in &candidates {
        if offered.iter().any(|o| o == candidate) {
            return candidate.clone();
        }
    }
    bare.to_owned()
}

fn parse_nonstream_anthropic(
    payload: &Value,
    is_oauth: bool,
    offered_tools: &[String],
) -> Vec<StreamEvent> {
    let mut events = Vec::new();
    let mut tool_slot = 0usize;
    if let Some(blocks) = payload.get("content").and_then(Value::as_array) {
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(t) = block.get("text").and_then(Value::as_str) {
                        events.push(StreamEvent::TextDelta { text: t.to_owned() });
                    }
                }
                Some("thinking") => {
                    if let Some(t) = block.get("thinking").and_then(Value::as_str) {
                        events.push(StreamEvent::ReasoningDelta { text: t.to_owned() });
                    }
                    if let Some(sig) = block.get("signature").and_then(Value::as_str) {
                        events.push(StreamEvent::ThinkingSignatureDelta {
                            signature: sig.to_owned(),
                        });
                    }
                }
                Some("redacted_thinking") => {
                    if let Some(data) = block.get("data").and_then(Value::as_str) {
                        events.push(StreamEvent::RedactedThinking {
                            data: data.to_owned(),
                        });
                    }
                }
                Some("tool_use") => {
                    let id = block
                        .get("id")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned);
                    let raw_name = block.get("name").and_then(Value::as_str).unwrap_or("");
                    let name = if is_oauth {
                        unprefix_oauth_tool_name(raw_name, offered_tools)
                    } else {
                        raw_name.to_owned()
                    };
                    let args = block
                        .get("input")
                        .map(|v| serde_json::to_string(v).unwrap_or_else(|_| "{}".to_string()))
                        .unwrap_or_else(|| "{}".to_string());
                    events.push(StreamEvent::ToolCallDelta {
                        index: tool_slot,
                        id,
                        name: Some(name),
                        arguments_delta: args,
                        thought_signature: None,
                    });
                    tool_slot += 1;
                }
                _ => {}
            }
        }
    }
    let usage = payload.get("usage").map(|u| TokenUsage {
        input_tokens: u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
        output_tokens: u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
        cache_read_tokens: u
            .get("cache_read_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cache_write_tokens: u
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        reasoning_tokens: 0,
    });
    let sr = payload
        .get("stop_reason")
        .and_then(Value::as_str)
        .unwrap_or("end_turn");
    events.push(StreamEvent::Done {
        finish_reason: FinishReason::from_provider_reason(sr, ApiMode::AnthropicMessages),
        usage,
    });
    events
}
