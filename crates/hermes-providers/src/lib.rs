//! LLM provider transports, 37 provider profiles, streaming & tool-call
//! accumulators, credential pool / auth, and `AuxiliaryClient` for `hermes-rs`.

pub mod accumulator;
pub mod anthropic;
pub mod auth;
pub mod auxiliary;
pub mod bedrock;
pub mod chat_completions;
pub mod external_process;
pub mod registry;
pub mod responses_api;
pub mod router;

use std::collections::BTreeMap;
use std::pin::Pin;
use std::time::Duration;

use async_trait::async_trait;
use futures::{Stream, StreamExt};
use hermes_types::wire::{
    ApiMode, FinishReason, Message, MessageContent, ReasoningEffort, StreamEvent, TokenUsage,
    ToolCall, ToolDefinition,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::accumulator::ToolCallAccumulator;

/// Errors returned by `ProviderTransport` implementations.
#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("HTTP error ({status}): {message}")]
    Http {
        status: u16,
        message: String,
        retryable: bool,
    },

    #[error("network/transport error: {0}")]
    Transport(#[from] reqwest::Error),

    #[error("stream parse error: {0}")]
    StreamParse(String),

    #[error("authentication error: {0}")]
    Auth(String),

    #[error("configuration error: {0}")]
    Config(String),

    #[error("request cancelled")]
    Cancelled,

    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl ProviderError {
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Http { retryable, .. } => *retryable,
            Self::Transport(e) => e.is_timeout() || e.is_connect(),
            _ => false,
        }
    }

    pub fn is_rate_limited(&self) -> bool {
        matches!(self, Self::Http { status: 429, .. })
    }

    pub fn is_unauthorized(&self) -> bool {
        matches!(
            self,
            Self::Http {
                status: 401 | 403,
                ..
            }
        )
    }
}

pub type ProviderResult<T> = std::result::Result<T, ProviderError>;

/// Stream of normalized `StreamEvent`s returned by `ProviderTransport::stream`.
pub type TransportStream = Pin<Box<dyn Stream<Item = ProviderResult<StreamEvent>> + Send>>;

/// Request parameters passed to any `ProviderTransport`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionRequest {
    pub model: String,
    pub messages: Vec<Message>,
    #[serde(default)]
    pub tools: Vec<ToolDefinition>,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub extra_headers: BTreeMap<String, String>,
    #[serde(default)]
    pub extra_body: BTreeMap<String, Value>,
    #[serde(default)]
    pub timeout: Option<Duration>,
}

impl CompletionRequest {
    pub fn new(model: impl Into<String>, messages: Vec<Message>) -> Self {
        Self {
            model: model.into(),
            messages,
            tools: Vec::new(),
            temperature: None,
            max_tokens: None,
            reasoning_effort: None,
            stream: true,
            session_id: None,
            extra_headers: BTreeMap::new(),
            extra_body: BTreeMap::new(),
            timeout: None,
        }
    }
}

/// Assembled non-streaming (or collected streaming) completion response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompletionResponse {
    pub message: Message,
    pub finish_reason: FinishReason,
    pub usage: Option<TokenUsage>,
}

/// Unified transport abstraction implemented by all 5 wire protocols.
#[async_trait]
pub trait ProviderTransport: Send + Sync {
    fn api_mode(&self) -> ApiMode;

    /// Stream normalized `StreamEvent`s for `request`. Must honor `cancel`.
    async fn stream(
        &self,
        request: CompletionRequest,
        cancel: CancellationToken,
    ) -> ProviderResult<TransportStream>;

    /// Complete a request and collect the full `CompletionResponse`.
    async fn complete(
        &self,
        request: CompletionRequest,
        cancel: CancellationToken,
    ) -> ProviderResult<CompletionResponse> {
        let stream = self.stream(request, cancel).await?;
        collect_stream(stream).await
    }
}

/// Collect a `TransportStream` into a `CompletionResponse`, assembling text,
/// reasoning, Anthropic signed/redacted thinking blocks, Responses API opaque
/// reasoning items, tool calls (via `ToolCallAccumulator`), and token usage.
pub async fn collect_stream(stream: TransportStream) -> ProviderResult<CompletionResponse> {
    collect_stream_with_observer(stream, |_| {}).await
}

/// Same as `collect_stream`, invoking `observer(&event)` live for each `StreamEvent` as it arrives.
pub async fn collect_stream_with_observer<F>(
    mut stream: TransportStream,
    mut observer: F,
) -> ProviderResult<CompletionResponse>
where
    F: FnMut(&StreamEvent),
{
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut thinking_sig = String::new();
    let mut reasoning_details: Vec<Value> = Vec::new();
    let mut codex_reasoning_items: Vec<Value> = Vec::new();
    let mut acc = ToolCallAccumulator::new();
    let mut finish_reason = FinishReason::Stop;
    let mut usage: Option<TokenUsage> = None;

    while let Some(item) = stream.next().await {
        let event = item?;
        observer(&event);
        match event {
            StreamEvent::TextDelta { text: delta } => text.push_str(&delta),
            StreamEvent::ReasoningDelta { text: delta } => reasoning.push_str(&delta),
            StreamEvent::ThinkingSignatureDelta { signature } => thinking_sig.push_str(&signature),
            StreamEvent::RedactedThinking { data } => {
                reasoning_details.push(json!({
                    "type": "redacted_thinking",
                    "data": data,
                }));
            }
            StreamEvent::ReasoningItem { item } => {
                codex_reasoning_items.push(item);
            }
            StreamEvent::ToolCallDelta {
                index,
                id,
                name,
                arguments_delta,
                thought_signature,
            } => {
                acc.feed(
                    Some(index),
                    id.as_deref(),
                    name.as_deref(),
                    Some(arguments_delta.as_str()),
                    thought_signature.as_deref(),
                );
            }
            StreamEvent::Usage { usage: u } => {
                usage.get_or_insert_with(TokenUsage::default).accumulate(&u);
            }
            StreamEvent::Done {
                finish_reason: fr,
                usage: u,
            } => {
                finish_reason = fr;
                if let Some(u) = u {
                    usage.get_or_insert_with(TokenUsage::default).accumulate(&u);
                }
            }
            StreamEvent::Error { message, retryable } => {
                return Err(ProviderError::Http {
                    status: 500,
                    message,
                    retryable,
                });
            }
        }
    }

    if !reasoning.is_empty() && !thinking_sig.is_empty() {
        reasoning_details.insert(
            0,
            json!({
                "type": "thinking",
                "thinking": reasoning,
                "signature": thinking_sig,
            }),
        );
    }

    let tool_calls: Vec<ToolCall> = acc.materialize();
    if !tool_calls.is_empty() && finish_reason == FinishReason::Stop {
        finish_reason = FinishReason::ToolCalls;
    }

    let content = if text.is_empty() {
        None
    } else {
        Some(MessageContent::Text(text))
    };

    let mut message = if tool_calls.is_empty() {
        let mut m =
            Message::assistant(content.unwrap_or_else(|| MessageContent::Text(String::new())));
        if m.content.as_ref().is_some_and(MessageContent::is_empty) {
            m.content = None;
        }
        m
    } else {
        Message::assistant_tool_calls(content, tool_calls)
    };

    message.finish_reason = Some(finish_reason);
    if !reasoning.is_empty() {
        message.reasoning = Some(reasoning);
    }
    if !reasoning_details.is_empty() {
        message.reasoning_details = Some(Value::Array(reasoning_details));
    }
    if !codex_reasoning_items.is_empty() {
        message.codex_reasoning_items = Some(Value::Array(codex_reasoning_items));
    }

    Ok(CompletionResponse {
        message,
        finish_reason,
        usage,
    })
}

/// Build a `reqwest::Client` with standard Hermes defaults.
/// Automatically bypasses system HTTP proxies for loopback URLs (`127.0.0.1`, `localhost`, `::1`)
/// so local servers (Ollama, LM Studio, vLLM, and local test fixtures) are never routed through a proxy.
pub(crate) fn build_http_client(
    base_url: Option<&str>,
    timeout: Option<Duration>,
) -> ProviderResult<reqwest::Client> {
    let mut builder = reqwest::Client::builder().use_rustls_tls();
    if base_url.is_some_and(is_loopback_url) {
        builder = builder.no_proxy();
    }
    if let Some(t) = timeout {
        builder = builder.timeout(t);
    }
    builder.build().map_err(ProviderError::Transport)
}

fn is_loopback_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http://127.0.0.1")
        || lower.starts_with("https://127.0.0.1")
        || lower.starts_with("http://localhost")
        || lower.starts_with("https://localhost")
        || lower.starts_with("http://[::1]")
        || lower.starts_with("https://[::1]")
}
