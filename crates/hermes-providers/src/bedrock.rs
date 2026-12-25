//! Native AWS Bedrock Converse & ConverseStream transport
//! (`api_mode = "bedrock_converse"`), using `aws-sigv4` for request signing
//! and `aws-smithy-eventstream` for binary AWS EventStream frame decoding.

use std::collections::{BTreeMap, VecDeque};
use std::time::SystemTime;

use async_trait::async_trait;
use aws_credential_types::Credentials;
use aws_sigv4::http_request::{SignableBody, SignableRequest, SigningSettings, sign};
use aws_sigv4::sign::v4;
use aws_smithy_eventstream::frame::{DecodedFrame, MessageFrameDecoder};
use aws_smithy_runtime_api::client::identity::Identity;
use bytes::BytesMut;
use futures::{StreamExt, stream};
use hermes_types::wire::{
    ApiMode, FinishReason, Message, MessageContent, Role, StreamEvent, TokenUsage, ToolDefinition,
};
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    CompletionRequest, ProviderError, ProviderResult, ProviderTransport, TransportStream,
    build_http_client,
};

/// AWS credentials & endpoint config for Bedrock Converse.
#[derive(Debug, Clone)]
pub struct BedrockConfig {
    pub region: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
    /// Optional custom endpoint override (used by tests / VPC endpoints).
    pub endpoint_override: Option<String>,
}

impl BedrockConfig {
    pub fn new(
        region: impl Into<String>,
        access_key_id: impl Into<String>,
        secret_access_key: impl Into<String>,
    ) -> Self {
        Self {
            region: region.into(),
            access_key_id: access_key_id.into(),
            secret_access_key: secret_access_key.into(),
            session_token: None,
            endpoint_override: None,
        }
    }

    pub fn from_env() -> ProviderResult<Self> {
        let region = std::env::var("AWS_REGION")
            .or_else(|_| std::env::var("AWS_DEFAULT_REGION"))
            .unwrap_or_else(|_| "us-east-1".to_string());
        let access_key_id = std::env::var("AWS_ACCESS_KEY_ID")
            .map_err(|_| ProviderError::Auth("AWS_ACCESS_KEY_ID not set".to_string()))?;
        let secret_access_key = std::env::var("AWS_SECRET_ACCESS_KEY")
            .map_err(|_| ProviderError::Auth("AWS_SECRET_ACCESS_KEY not set".to_string()))?;
        let session_token = std::env::var("AWS_SESSION_TOKEN").ok();
        Ok(Self {
            region,
            access_key_id,
            secret_access_key,
            session_token,
            endpoint_override: None,
        })
    }
}

/// Native AWS Bedrock Converse / ConverseStream transport.
pub struct BedrockTransport {
    config: BedrockConfig,
    client: reqwest::Client,
}

impl BedrockTransport {
    pub fn new(config: BedrockConfig) -> ProviderResult<Self> {
        let client = build_http_client(config.endpoint_override.as_deref(), None)?;
        Ok(Self { config, client })
    }

    fn endpoint(&self, model: &str, streaming: bool) -> String {
        let base = match &self.config.endpoint_override {
            Some(ov) => ov.trim_end_matches('/').to_owned(),
            None => format!(
                "https://bedrock-runtime.{}.amazonaws.com",
                self.config.region
            ),
        };
        let suffix = if streaming {
            "converse-stream"
        } else {
            "converse"
        };
        let encoded_model = model.replace(':', "%3A").replace('/', "%2F");
        format!("{base}/model/{encoded_model}/{suffix}")
    }

    fn sign_request(&self, url: &str, body_bytes: &[u8]) -> ProviderResult<HeaderMap> {
        let creds = Credentials::new(
            &self.config.access_key_id,
            &self.config.secret_access_key,
            self.config.session_token.clone(),
            None,
            "hermes-bedrock",
        );
        let identity = Identity::new(creds, None);
        let signing_settings = SigningSettings::default();
        let signing_params = v4::SigningParams::builder()
            .identity(&identity)
            .region(&self.config.region)
            .name("bedrock")
            .time(SystemTime::now())
            .settings(signing_settings)
            .build()
            .map_err(|e| ProviderError::Auth(format!("SigV4 params error: {e}")))?
            .into();

        let signable = SignableRequest::new(
            "POST",
            url,
            std::iter::once(("content-type", "application/json")),
            SignableBody::Bytes(body_bytes),
        )
        .map_err(|e| ProviderError::Auth(format!("SigV4 signable request error: {e}")))?;

        let (signing_instructions, _sig) = sign(signable, &signing_params)
            .map_err(|e| ProviderError::Auth(format!("SigV4 sign error: {e}")))?
            .into_parts();

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        for (name, value) in signing_instructions.headers() {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                headers.insert(hn, hv);
            }
        }
        Ok(headers)
    }

    fn build_body(&self, req: &CompletionRequest) -> Value {
        let (system, messages) = convert_messages_to_converse(&req.messages);
        let mut body = Map::new();
        body.insert("messages".to_string(), Value::Array(messages));
        if !system.is_empty() {
            body.insert("system".to_string(), Value::Array(system));
        }
        let mut inf_cfg = Map::new();
        if let Some(max_tokens) = req.max_tokens {
            inf_cfg.insert("maxTokens".to_string(), json!(max_tokens));
        }
        if let Some(temp) = req.temperature {
            inf_cfg.insert("temperature".to_string(), json!(temp));
        }
        if !inf_cfg.is_empty() {
            body.insert("inferenceConfig".to_string(), Value::Object(inf_cfg));
        }
        if !req.tools.is_empty() {
            body.insert(
                "toolConfig".to_string(),
                convert_tools_to_converse(&req.tools),
            );
        }
        Value::Object(body)
    }
}

#[async_trait]
impl ProviderTransport for BedrockTransport {
    fn api_mode(&self) -> ApiMode {
        ApiMode::BedrockConverse
    }

    async fn stream(
        &self,
        request: CompletionRequest,
        cancel: CancellationToken,
    ) -> ProviderResult<TransportStream> {
        let is_streaming = request.stream;
        let url = self.endpoint(&request.model, is_streaming);
        let body_val = self.build_body(&request);
        let body_bytes = serde_json::to_vec(&body_val)?;
        let headers = self.sign_request(&url, &body_bytes)?;

        let mut req_builder = self.client.post(&url).headers(headers).body(body_bytes);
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
            return Err(ProviderError::Http {
                status: code,
                message: text,
                retryable: code == 429 || code >= 500,
            });
        }

        if !is_streaming {
            let payload: Value = tokio::select! {
                _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
                res = response.json() => res?,
            };
            let events = parse_nonstream_converse(&payload);
            return Ok(Box::pin(stream::iter(events.into_iter().map(Ok))));
        }

        let byte_stream = response.bytes_stream();
        let state = BedrockStreamState::default();

        let out_stream = stream::unfold(
            (
                byte_stream,
                cancel,
                BytesMut::new(),
                MessageFrameDecoder::new(),
                state,
                VecDeque::new(),
                false,
            ),
            |(mut bs, cancel, mut buf, mut decoder, mut st, mut queue, mut finished)| async move {
                loop {
                    if let Some(ev) = queue.pop_front() {
                        return Some((ev, (bs, cancel, buf, decoder, st, queue, finished)));
                    }
                    // Try decoding any complete EventStream frames currently in `buf`.
                    while !buf.is_empty() {
                        match decoder.decode_frame(&mut buf) {
                            Ok(DecodedFrame::Incomplete) => break,
                            Ok(DecodedFrame::Complete(msg)) => {
                                let event_type = msg
                                    .headers()
                                    .iter()
                                    .find(|h| h.name().as_str() == ":event-type")
                                    .and_then(|h| h.value().as_string().ok())
                                    .map(|s| s.as_str().to_owned())
                                    .unwrap_or_default();
                                let msg_type = msg
                                    .headers()
                                    .iter()
                                    .find(|h| h.name().as_str() == ":message-type")
                                    .and_then(|h| h.value().as_string().ok())
                                    .map(|s| s.as_str().to_owned())
                                    .unwrap_or_default();

                                if msg_type == "exception" {
                                    let text = String::from_utf8_lossy(msg.payload()).into_owned();
                                    queue.push_back(Ok(StreamEvent::Error {
                                        message: text,
                                        retryable: true,
                                    }));
                                } else if let Ok(payload) =
                                    serde_json::from_slice::<Value>(msg.payload())
                                {
                                    for ev in st.handle_event(&event_type, &payload) {
                                        queue.push_back(Ok(ev));
                                    }
                                }
                            }
                            Err(e) => {
                                finished = true;
                                return Some((
                                    Err(ProviderError::StreamParse(format!(
                                        "Bedrock EventStream frame error: {e}"
                                    ))),
                                    (bs, cancel, buf, decoder, st, queue, finished),
                                ));
                            }
                        }
                    }
                    if let Some(ev) = queue.pop_front() {
                        return Some((ev, (bs, cancel, buf, decoder, st, queue, finished)));
                    }
                    if finished {
                        return None;
                    }
                    let next_chunk = tokio::select! {
                        _ = cancel.cancelled() => {
                            finished = true;
                            return Some((
                                Err(ProviderError::Cancelled),
                                (bs, cancel, buf, decoder, st, queue, finished),
                            ));
                        }
                        item = bs.next() => item,
                    };
                    match next_chunk {
                        None => {
                            finished = true;
                            if let Some(fr) = st.pending_stop.take() {
                                queue.push_back(Ok(StreamEvent::Done {
                                    finish_reason: fr,
                                    usage: st.usage,
                                }));
                            }
                        }
                        Some(Err(e)) => {
                            finished = true;
                            return Some((
                                Err(ProviderError::Transport(e)),
                                (bs, cancel, buf, decoder, st, queue, finished),
                            ));
                        }
                        Some(Ok(chunk)) => {
                            buf.extend_from_slice(&chunk);
                        }
                    }
                }
            },
        );

        Ok(Box::pin(out_stream))
    }
}

#[derive(Default)]
struct BedrockStreamState {
    tool_slot_by_block: BTreeMap<usize, usize>,
    next_tool_slot: usize,
    pending_stop: Option<FinishReason>,
    usage: Option<TokenUsage>,
}

impl BedrockStreamState {
    fn handle_event(&mut self, event_type: &str, payload: &Value) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        match event_type {
            "contentBlockStart" => {
                let block_idx = payload
                    .get("contentBlockIndex")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                if let Some(tu) = payload.get("start").and_then(|s| s.get("toolUse")) {
                    let slot = self.next_tool_slot;
                    self.next_tool_slot += 1;
                    self.tool_slot_by_block.insert(block_idx, slot);
                    out.push(StreamEvent::ToolCallDelta {
                        index: slot,
                        id: tu
                            .get("toolUseId")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned),
                        name: tu
                            .get("name")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned),
                        arguments_delta: String::new(),
                        thought_signature: None,
                    });
                }
            }
            "contentBlockDelta" => {
                let block_idx = payload
                    .get("contentBlockIndex")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                if let Some(delta) = payload.get("delta") {
                    if let Some(t) = delta.get("text").and_then(Value::as_str) {
                        out.push(StreamEvent::TextDelta { text: t.to_owned() });
                    }
                    if let Some(r) = delta
                        .get("reasoningContent")
                        .and_then(|rc| rc.get("text"))
                        .and_then(Value::as_str)
                    {
                        out.push(StreamEvent::ReasoningDelta { text: r.to_owned() });
                    }
                    if let Some(inp) = delta
                        .get("toolUse")
                        .and_then(|tu| tu.get("input"))
                        .and_then(Value::as_str)
                        && let Some(&slot) = self.tool_slot_by_block.get(&block_idx)
                    {
                        out.push(StreamEvent::ToolCallDelta {
                            index: slot,
                            id: None,
                            name: None,
                            arguments_delta: inp.to_owned(),
                            thought_signature: None,
                        });
                    }
                }
            }
            "messageStop" => {
                let sr = payload
                    .get("stopReason")
                    .and_then(Value::as_str)
                    .unwrap_or("end_turn");
                self.pending_stop = Some(FinishReason::from_provider_reason(
                    sr,
                    ApiMode::BedrockConverse,
                ));
            }
            "metadata" => {
                if let Some(u) = payload.get("usage") {
                    let usage = TokenUsage {
                        input_tokens: u.get("inputTokens").and_then(Value::as_u64).unwrap_or(0),
                        output_tokens: u.get("outputTokens").and_then(Value::as_u64).unwrap_or(0),
                        cache_read_tokens: u
                            .get("cacheReadInputTokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0),
                        cache_write_tokens: u
                            .get("cacheWriteInputTokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0),
                        reasoning_tokens: 0,
                    };
                    self.usage = Some(usage);
                }
                if let Some(fr) = self.pending_stop.take() {
                    out.push(StreamEvent::Done {
                        finish_reason: fr,
                        usage: self.usage,
                    });
                }
            }
            _ => {}
        }
        out
    }
}

fn convert_messages_to_converse(messages: &[Message]) -> (Vec<Value>, Vec<Value>) {
    let mut system = Vec::new();
    let mut out = Vec::new();
    for msg in messages {
        match msg.role {
            Role::System | Role::Developer => {
                if let Some(ref c) = msg.content {
                    let t = c.as_text();
                    if !t.is_empty() {
                        system.push(json!({ "text": t }));
                    }
                }
            }
            Role::User => {
                let t = msg
                    .content
                    .as_ref()
                    .map(MessageContent::as_text)
                    .unwrap_or_default();
                out.push(json!({ "role": "user", "content": [{ "text": t }] }));
            }
            Role::Assistant => {
                let mut content = Vec::new();
                if let Some(ref c) = msg.content {
                    let t = c.as_text();
                    if !t.is_empty() {
                        content.push(json!({ "text": t }));
                    }
                }
                if let Some(ref tcs) = msg.tool_calls {
                    for tc in tcs {
                        let input: Value = serde_json::from_str(&tc.function.arguments)
                            .unwrap_or_else(|_| json!({}));
                        content.push(json!({
                            "toolUse": {
                                "toolUseId": tc.id,
                                "name": tc.function.name,
                                "input": input,
                            }
                        }));
                    }
                }
                if !content.is_empty() {
                    out.push(json!({ "role": "assistant", "content": content }));
                }
            }
            Role::Tool => {
                let t = msg
                    .content
                    .as_ref()
                    .map(MessageContent::as_text)
                    .unwrap_or_default();
                let block = json!({
                    "toolResult": {
                        "toolUseId": msg.tool_call_id.clone().unwrap_or_default(),
                        "content": [{ "text": t }],
                    }
                });
                out.push(json!({ "role": "user", "content": [block] }));
            }
        }
    }
    (system, out)
}

fn convert_tools_to_converse(tools: &[ToolDefinition]) -> Value {
    let specs: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "toolSpec": {
                    "name": t.name,
                    "description": t.description,
                    "inputSchema": { "json": t.parameters },
                }
            })
        })
        .collect();
    json!({ "tools": specs })
}

fn parse_nonstream_converse(payload: &Value) -> Vec<StreamEvent> {
    let mut events = Vec::new();
    let mut slot = 0usize;
    if let Some(blocks) = payload
        .get("output")
        .and_then(|o| o.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
    {
        for block in blocks {
            if let Some(t) = block.get("text").and_then(Value::as_str) {
                events.push(StreamEvent::TextDelta { text: t.to_owned() });
            }
            if let Some(tu) = block.get("toolUse") {
                let id = tu
                    .get("toolUseId")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                let name = tu
                    .get("name")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                let args = tu
                    .get("input")
                    .map(|v| serde_json::to_string(v).unwrap_or_else(|_| "{}".to_string()))
                    .unwrap_or_else(|| "{}".to_string());
                events.push(StreamEvent::ToolCallDelta {
                    index: slot,
                    id,
                    name,
                    arguments_delta: args,
                    thought_signature: None,
                });
                slot += 1;
            }
        }
    }
    let usage = payload.get("usage").map(|u| TokenUsage {
        input_tokens: u.get("inputTokens").and_then(Value::as_u64).unwrap_or(0),
        output_tokens: u.get("outputTokens").and_then(Value::as_u64).unwrap_or(0),
        cache_read_tokens: u
            .get("cacheReadInputTokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cache_write_tokens: u
            .get("cacheWriteInputTokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        reasoning_tokens: 0,
    });
    let sr = payload
        .get("stopReason")
        .and_then(Value::as_str)
        .unwrap_or("end_turn");
    events.push(StreamEvent::Done {
        finish_reason: FinishReason::from_provider_reason(sr, ApiMode::BedrockConverse),
        usage,
    });
    events
}
