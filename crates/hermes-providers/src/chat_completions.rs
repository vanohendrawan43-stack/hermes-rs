//! OpenAI Chat Completions transport (`api_mode = "chat_completions"`).
//! Supports OpenRouter, OpenAI, Nous Portal, Ollama, vLLM, DeepSeek, Z.AI,
//! Kimi, Alibaba, NVIDIA NIM, Fireworks, DeepInfra, HuggingFace, etc.

use std::collections::BTreeMap;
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

use crate::auth::CredentialPool;
use crate::{
    CompletionRequest, ProviderError, ProviderResult, ProviderTransport, TransportStream,
    build_http_client,
};

/// Configuration for `ChatCompletionsTransport`.
#[derive(Debug, Clone)]
pub struct ChatCompletionsConfig {
    pub base_url: String,
    pub credentials: Option<Arc<CredentialPool>>,
    pub default_headers: BTreeMap<String, String>,
    pub session_affinity_header: Option<String>,
}

impl ChatCompletionsConfig {
    pub fn new(base_url: impl Into<String>, api_key: Option<String>) -> Self {
        let credentials = api_key
            .filter(|k| !k.trim().is_empty())
            .map(|k| Arc::new(CredentialPool::from_single(k)));
        Self {
            base_url: base_url.into(),
            credentials,
            default_headers: BTreeMap::new(),
            session_affinity_header: None,
        }
    }
}

/// OpenAI-compatible Chat Completions transport (SSE streaming + non-streaming).
pub struct ChatCompletionsTransport {
    config: ChatCompletionsConfig,
    client: reqwest::Client,
}

impl ChatCompletionsTransport {
    pub fn new(config: ChatCompletionsConfig) -> ProviderResult<Self> {
        let client = build_http_client(Some(&config.base_url), None)?;
        Ok(Self { config, client })
    }

    fn endpoint(&self) -> String {
        let base = self.config.base_url.trim_end_matches('/');
        if base.ends_with("/chat/completions") {
            base.to_owned()
        } else {
            format!("{base}/chat/completions")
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

        if let Some(ref aff_hdr) = self.config.session_affinity_header
            && let Some(ref sid) = req.session_id
            && let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(aff_hdr.as_bytes()),
                HeaderValue::from_str(sid),
            )
        {
            headers.insert(name, val);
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

    fn build_body(&self, req: &CompletionRequest) -> Value {
        let messages: Vec<Value> = req.messages.iter().map(message_to_openai).collect();
        let mut body = Map::new();
        body.insert("model".to_string(), Value::String(req.model.clone()));
        body.insert("messages".to_string(), Value::Array(messages));
        body.insert("stream".to_string(), Value::Bool(req.stream));
        if req.stream {
            body.insert(
                "stream_options".to_string(),
                json!({ "include_usage": true }),
            );
        }
        if !req.tools.is_empty() {
            let tools: Vec<Value> = req.tools.iter().map(tool_to_openai).collect();
            body.insert("tools".to_string(), Value::Array(tools));
        }
        if let Some(temp) = req.temperature {
            body.insert("temperature".to_string(), json!(temp));
        }
        if let Some(max_tokens) = req.max_tokens {
            body.insert("max_tokens".to_string(), json!(max_tokens));
        }
        if let Some(effort) = req.reasoning_effort {
            if effort == ReasoningEffort::None {
                body.insert("reasoning".to_string(), json!({ "enabled": false }));
            } else {
                body.insert(
                    "reasoning".to_string(),
                    json!({ "enabled": true, "effort": effort.as_str() }),
                );
            }
        }
        for (k, v) in &req.extra_body {
            body.insert(k.clone(), v.clone());
        }
        Value::Object(body)
    }
}

#[async_trait]
impl ProviderTransport for ChatCompletionsTransport {
    fn api_mode(&self) -> ApiMode {
        ApiMode::ChatCompletions
    }

    async fn stream(
        &self,
        request: CompletionRequest,
        cancel: CancellationToken,
    ) -> ProviderResult<TransportStream> {
        let (headers, active_key) = self.build_headers(&request)?;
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

        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let response_is_sse = content_type.contains("text/event-stream");
        let response_is_json = content_type.contains("application/json");

        // Resilient SSE vs JSON handling (Wave 3 Bug #5):
        // - If server returned `application/json` even when streaming was requested, parse JSON.
        // - If server returned `text/event-stream` (or `data:` body) even when non-streaming was requested, parse SSE.
        if (!is_streaming && !response_is_sse) || (is_streaming && response_is_json) {
            let raw_text = tokio::select! {
                _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
                res = response.text() => res?,
            };
            let trimmed = raw_text.trim_start();
            if trimmed.starts_with("data:") {
                let mut events = Vec::new();
                for line in raw_text.lines() {
                    let l = line.trim();
                    if let Some(data) = l.strip_prefix("data:") {
                        let d = data.trim();
                        if d.is_empty() || d == "[DONE]" {
                            continue;
                        }
                        if let Ok(chunk) = serde_json::from_str::<Value>(d) {
                            events.extend(parse_sse_chunk(&chunk));
                        }
                    }
                }
                return Ok(Box::pin(stream::iter(events.into_iter().map(Ok))));
            }
            let payload: Value = serde_json::from_str(&raw_text)?;
            let events = parse_nonstream_response(&payload)?;
            return Ok(Box::pin(stream::iter(events.into_iter().map(Ok))));
        }

        let byte_stream = response.bytes_stream().eventsource();
        let out_stream = stream::unfold(
            (
                byte_stream,
                cancel,
                std::collections::VecDeque::new(),
                false,
            ),
            |(mut es, cancel, mut queue, mut finished)| async move {
                loop {
                    if let Some(ev) = queue.pop_front() {
                        return Some((ev, (es, cancel, queue, finished)));
                    }
                    if finished {
                        return None;
                    }
                    let next_item = tokio::select! {
                        _ = cancel.cancelled() => {
                            finished = true;
                            return Some((Err(ProviderError::Cancelled), (es, cancel, queue, finished)));
                        }
                        item = es.next() => item,
                    };
                    match next_item {
                        None => return None,
                        Some(Err(e)) => {
                            finished = true;
                            return Some((
                                Err(ProviderError::StreamParse(e.to_string())),
                                (es, cancel, queue, finished),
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
                                    for ev in parse_sse_chunk(&chunk) {
                                        queue.push_back(Ok(ev));
                                    }
                                }
                                Err(e) => {
                                    queue.push_back(Err(ProviderError::StreamParse(format!(
                                        "invalid SSE JSON: {e}"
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

fn message_to_openai(msg: &Message) -> Value {
    let mut obj = Map::new();
    obj.insert(
        "role".to_string(),
        Value::String(msg.role.as_str().to_owned()),
    );
    match &msg.content {
        Some(MessageContent::Text(s)) => {
            obj.insert("content".to_string(), Value::String(s.clone()));
        }
        Some(MessageContent::Parts(parts)) => {
            obj.insert(
                "content".to_string(),
                serde_json::to_value(parts).unwrap_or(Value::Null),
            );
        }
        None => {
            if msg.role != Role::Assistant || msg.tool_calls.is_none() {
                obj.insert("content".to_string(), Value::String(String::new()));
            }
        }
    }
    if let Some(ref cid) = msg.tool_call_id {
        obj.insert("tool_call_id".to_string(), Value::String(cid.clone()));
    }
    if let Some(ref name) = msg.tool_name {
        obj.insert("name".to_string(), Value::String(name.clone()));
    }
    if let Some(ref tcs) = msg.tool_calls {
        let arr: Vec<Value> = tcs
            .iter()
            .map(|tc| {
                let mut fn_obj = json!({
                    "name": tc.function.name,
                    "arguments": tc.function.arguments,
                });
                if let Some(ref sig) = tc.thought_signature
                    && let Some(m) = fn_obj.as_object_mut()
                {
                    m.insert("thought_signature".to_string(), Value::String(sig.clone()));
                }
                json!({
                    "id": tc.id,
                    "type": tc.call_type,
                    "function": fn_obj,
                })
            })
            .collect();
        obj.insert("tool_calls".to_string(), Value::Array(arr));
    }
    Value::Object(obj)
}

fn tool_to_openai(tool: &ToolDefinition) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": tool.name,
            "description": tool.description,
            "parameters": tool.parameters,
        }
    })
}

fn parse_usage(val: &Value) -> Option<TokenUsage> {
    let u = val.get("usage")?.as_object()?;
    let input_tokens = u
        .get("prompt_tokens")
        .or_else(|| u.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = u
        .get("completion_tokens")
        .or_else(|| u.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_read_tokens = u
        .get("prompt_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let reasoning_tokens = u
        .get("completion_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Some(TokenUsage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens: 0,
        reasoning_tokens,
    })
}

fn parse_sse_chunk(chunk: &Value) -> Vec<StreamEvent> {
    let mut events = Vec::new();
    if let Some(err) = chunk.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("upstream stream error")
            .to_owned();
        events.push(StreamEvent::Error {
            message: msg,
            retryable: true,
        });
        return events;
    }

    let usage = parse_usage(chunk);
    if let Some(choices) = chunk.get("choices").and_then(Value::as_array)
        && let Some(choice) = choices.first()
    {
        if let Some(delta) = choice.get("delta") {
            if let Some(r) = delta
                .get("reasoning_content")
                .or_else(|| delta.get("reasoning"))
                .and_then(Value::as_str)
                && !r.is_empty()
            {
                events.push(StreamEvent::ReasoningDelta { text: r.to_owned() });
            }
            if let Some(c) = delta.get("content").and_then(Value::as_str)
                && !c.is_empty()
            {
                events.push(StreamEvent::TextDelta { text: c.to_owned() });
            }
            if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
                for tc in tcs {
                    let index = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let id = tc.get("id").and_then(|v| {
                        v.as_str()
                            .map(ToOwned::to_owned)
                            .or_else(|| v.as_i64().map(|n| n.to_string()))
                    });
                    let fn_obj = tc.get("function");
                    let name = fn_obj
                        .and_then(|f| f.get("name"))
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned);
                    let arguments_delta = fn_obj
                        .and_then(|f| f.get("arguments"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let thought_signature = fn_obj
                        .and_then(|f| f.get("thought_signature"))
                        .and_then(Value::as_str)
                        .or_else(|| {
                            tc.get("extra_content")
                                .and_then(|e| e.get("google"))
                                .and_then(|g| g.get("thought_signature"))
                                .and_then(Value::as_str)
                        })
                        .map(ToOwned::to_owned);

                    events.push(StreamEvent::ToolCallDelta {
                        index,
                        id,
                        name,
                        arguments_delta,
                        thought_signature,
                    });
                }
            }
        }
        if let Some(fr) = choice.get("finish_reason").and_then(Value::as_str) {
            events.push(StreamEvent::Done {
                finish_reason: FinishReason::from_provider_reason(fr, ApiMode::ChatCompletions),
                usage,
            });
            return events;
        }
    }

    if let Some(u) = usage {
        events.push(StreamEvent::Usage { usage: u });
    }
    events
}

fn parse_nonstream_response(payload: &Value) -> ProviderResult<Vec<StreamEvent>> {
    let mut events = Vec::new();
    let usage = parse_usage(payload);
    let choice = payload
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .ok_or_else(|| ProviderError::StreamParse("missing choices[0] in response".to_string()))?;

    let msg = choice
        .get("message")
        .ok_or_else(|| ProviderError::StreamParse("missing choices[0].message".to_string()))?;

    if let Some(r) = msg
        .get("reasoning_content")
        .or_else(|| msg.get("reasoning"))
        .and_then(Value::as_str)
        && !r.is_empty()
    {
        events.push(StreamEvent::ReasoningDelta { text: r.to_owned() });
    }
    if let Some(c) = msg.get("content").and_then(Value::as_str)
        && !c.is_empty()
    {
        events.push(StreamEvent::TextDelta { text: c.to_owned() });
    }
    if let Some(tcs) = msg.get("tool_calls").and_then(Value::as_array) {
        for (idx, tc) in tcs.iter().enumerate() {
            let id = tc.get("id").and_then(Value::as_str).map(ToOwned::to_owned);
            let fn_obj = tc.get("function");
            let name = fn_obj
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let arguments_delta = fn_obj
                .and_then(|f| f.get("arguments"))
                .and_then(Value::as_str)
                .unwrap_or("{}")
                .to_owned();
            let thought_signature = fn_obj
                .and_then(|f| f.get("thought_signature"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            events.push(StreamEvent::ToolCallDelta {
                index: idx,
                id,
                name,
                arguments_delta,
                thought_signature,
            });
        }
    }
    let fr = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .unwrap_or("stop");
    events.push(StreamEvent::Done {
        finish_reason: FinishReason::from_provider_reason(fr, ApiMode::ChatCompletions),
        usage,
    });
    Ok(events)
}
