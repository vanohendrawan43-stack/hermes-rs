//! Canonical LLM wire types shared across `hermes-providers`, `hermes-core`,
//! `hermes-memory`, `hermes-tools`, `hermes-gateway`, and `hermes-batch`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Supported provider wire protocols (`api_mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ApiMode {
    #[default]
    ChatCompletions,
    AnthropicMessages,
    CodexResponses,
    BedrockConverse,
    ExternalProcess,
}

impl ApiMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ChatCompletions => "chat_completions",
            Self::AnthropicMessages => "anthropic_messages",
            Self::CodexResponses => "codex_responses",
            Self::BedrockConverse => "bedrock_converse",
            Self::ExternalProcess => "external_process",
        }
    }
}

/// Normalized `finish_reason` vocabulary across all transports.
/// Mirrors `agent/turn_response_check.py::_derive_finish_reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    Stop,
    ToolCalls,
    Length,
    ContentFilter,
    Incomplete,
}

impl FinishReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::ToolCalls => "tool_calls",
            Self::Length => "length",
            Self::ContentFilter => "content_filter",
            Self::Incomplete => "incomplete",
        }
    }

    /// Normalize a provider-specific stop/finish reason string into the canonical vocabulary.
    pub fn from_provider_reason(raw: &str, api_mode: ApiMode) -> Self {
        match (api_mode, raw) {
            (_, "stop" | "end_turn" | "stop_sequence" | "completed" | "failed" | "cancelled") => {
                Self::Stop
            }
            (_, "tool_calls" | "tool_use" | "function_call") => Self::ToolCalls,
            (_, "length" | "max_tokens" | "model_context_window_exceeded") => Self::Length,
            (_, "content_filter" | "refusal" | "guardrail_intervened" | "content_filtered") => {
                Self::ContentFilter
            }
            (ApiMode::CodexResponses, "incomplete") => Self::Incomplete,
            (_, "incomplete") => Self::Length,
            _ => Self::Stop,
        }
    }
}

/// Reasoning effort levels matching `hermes_constants.py::VALID_REASONING_EFFORTS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
    Ultra,
    Persistent,
}

impl ReasoningEffort {
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" | "off" | "disabled" => Some(Self::None),
            "minimal" => Some(Self::Minimal),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" => Some(Self::Xhigh),
            "max" => Some(Self::Max),
            "ultra" => Some(Self::Ultra),
            "persistent" => Some(Self::Persistent),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
            Self::Ultra => "ultra",
            Self::Persistent => "persistent",
        }
    }
}

/// Conversation message role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    Developer,
    User,
    Assistant,
    Tool,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Developer => "developer",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }
}

/// Image URL payload inside multimodal content parts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageUrl {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Multimodal content part.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text { text: String },
    ImageUrl { image_url: ImageUrl },
}

/// Message content: either plain text or multimodal parts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MessageContent {
    Text(String),
    Parts(Vec<ContentPart>),
}

impl MessageContent {
    /// Extract concatenated text content.
    pub fn as_text(&self) -> String {
        match self {
            Self::Text(s) => s.clone(),
            Self::Parts(parts) => parts
                .iter()
                .filter_map(|p| match p {
                    ContentPart::Text { text } => Some(text.as_str()),
                    ContentPart::ImageUrl { .. } => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }

    pub fn is_empty(&self) -> bool {
        match self {
            Self::Text(s) => s.is_empty(),
            Self::Parts(parts) => parts.is_empty(),
        }
    }
}

impl From<String> for MessageContent {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<&str> for MessageContent {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

/// Function call payload inside a `ToolCall`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallFunction {
    pub name: String,
    /// Raw JSON argument string (as returned by the LLM).
    pub arguments: String,
}

/// Canonical tool call emitted by an assistant turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type", default = "default_tool_call_type")]
    pub call_type: String,
    pub function: ToolCallFunction,
    /// Optional Gemini / provider-specific thought signature for replay.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thought_signature: Option<String>,
    /// Optional provider-specific extra fields preserved across replays.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Value>,
}

fn default_tool_call_type() -> String {
    "function".to_string()
}

/// Canonical conversation message compatible with `state.db` and all provider adapters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<MessageContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<FinishReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_details: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_reasoning_items: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_message_items: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_uid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_uid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_uids: Option<BTreeMap<String, Value>>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub compressed_summary: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl Message {
    pub fn system(content: impl Into<MessageContent>) -> Self {
        Self::new(Role::System, Some(content.into()))
    }

    pub fn user(content: impl Into<MessageContent>) -> Self {
        Self::new(Role::User, Some(content.into()))
    }

    pub fn assistant(content: impl Into<MessageContent>) -> Self {
        Self::new(Role::Assistant, Some(content.into()))
    }

    pub fn assistant_tool_calls(
        content: Option<MessageContent>,
        tool_calls: Vec<ToolCall>,
    ) -> Self {
        let mut msg = Self::new(Role::Assistant, content);
        msg.tool_calls = Some(tool_calls);
        msg.finish_reason = Some(FinishReason::ToolCalls);
        msg
    }

    pub fn tool_result(
        tool_call_id: impl Into<String>,
        tool_name: impl Into<String>,
        content: impl Into<MessageContent>,
    ) -> Self {
        let mut msg = Self::new(Role::Tool, Some(content.into()));
        msg.tool_call_id = Some(tool_call_id.into());
        msg.tool_name = Some(tool_name.into());
        msg
    }

    fn new(role: Role, content: Option<MessageContent>) -> Self {
        Self {
            role,
            content,
            tool_call_id: None,
            tool_name: None,
            tool_calls: None,
            finish_reason: None,
            reasoning: None,
            reasoning_content: None,
            reasoning_details: None,
            codex_reasoning_items: None,
            codex_message_items: None,
            message_uid: None,
            tool_call_uid: None,
            tool_call_uids: None,
            compressed_summary: false,
        }
    }

    /// Returns `true` if this message has non-empty text, parts, reasoning, or tool calls.
    pub fn has_payload(&self) -> bool {
        if let Some(ref c) = self.content
            && !c.is_empty()
        {
            return true;
        }
        if let Some(ref tcs) = self.tool_calls
            && !tcs.is_empty()
        {
            return true;
        }
        if let Some(ref r) = self.reasoning
            && !r.is_empty()
        {
            return true;
        }
        if let Some(ref rc) = self.reasoning_content
            && !rc.is_empty()
        {
            return true;
        }
        false
    }
}

/// JSON-Schema tool definition sent to LLM providers (OpenAI function-calling shape).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// Result returned by executing a tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    pub content: MessageContent,
    pub is_error: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

impl ToolResult {
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: MessageContent::Text(content.into()),
            is_error: false,
            metadata: None,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            content: MessageContent::Text(message.into()),
            is_error: true,
            metadata: None,
        }
    }

    pub fn multimodal(parts: Vec<ContentPart>) -> Self {
        Self {
            content: MessageContent::Parts(parts),
            is_error: false,
            metadata: None,
        }
    }
}

/// Token accounting reported by a single LLM API call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
}

impl TokenUsage {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens + self.output_tokens
    }

    pub fn accumulate(&mut self, other: &Self) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(other.cache_read_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(other.cache_write_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(other.reasoning_tokens);
    }
}

/// Normalized streaming events emitted by `ProviderTransport`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    TextDelta {
        text: String,
    },
    ReasoningDelta {
        text: String,
    },
    /// Cryptographic signature delta for Anthropic signed thinking blocks.
    ThinkingSignatureDelta {
        signature: String,
    },
    /// Opaque redacted thinking block emitted by Anthropic Messages API.
    RedactedThinking {
        data: String,
    },
    /// Opaque reasoning item emitted by OpenAI Responses API (`codex_responses`) for replay.
    ReasoningItem {
        item: Value,
    },
    ToolCallDelta {
        index: usize,
        id: Option<String>,
        name: Option<String>,
        arguments_delta: String,
        thought_signature: Option<String>,
    },
    Usage {
        usage: TokenUsage,
    },
    Done {
        finish_reason: FinishReason,
        usage: Option<TokenUsage>,
    },
    Error {
        message: String,
        retryable: bool,
    },
}
