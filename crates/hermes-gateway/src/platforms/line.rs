//! LINE Messaging API adapter mirrored from
//! `./reference/hermes-agent/plugins/platforms/line/`.
//!
//! - Env vars: `LINE_CHANNEL_ACCESS_TOKEN`, `LINE_CHANNEL_SECRET` (optional `LINE_API_BASE`)
//! - Webhook: `X-Line-Signature` (`base64(HMAC-SHA256(channel_secret, body))`)
//! - Outbound: Reply API (`/v2/bot/message/reply` when `reply_token` provided) & Push API (`/v2/bot/message/push`)

use std::collections::HashMap;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use serde_json::{Value, json};

use crate::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use crate::platforms::webhook::hmac_sha256;
use crate::platforms::{build_http_client, constant_time_eq};
use crate::session::{Platform, SessionSource};

pub const DEFAULT_LINE_API_BASE: &str = "https://api.line.me";

pub struct LineAdapter {
    channel_access_token: String,
    channel_secret: String,
    api_base: String,
    client: reqwest::Client,
}

impl LineAdapter {
    pub fn new(
        channel_access_token: impl Into<String>,
        channel_secret: impl Into<String>,
        api_base: Option<String>,
    ) -> Self {
        let base = api_base
            .unwrap_or_else(|| DEFAULT_LINE_API_BASE.to_string())
            .trim_end_matches('/')
            .to_string();
        let client = build_http_client(&base);
        Self {
            channel_access_token: channel_access_token.into(),
            channel_secret: channel_secret.into(),
            api_base: base,
            client,
        }
    }

    pub fn from_env() -> Option<Self> {
        let tok = std::env::var("LINE_CHANNEL_ACCESS_TOKEN").ok()?;
        let sec = std::env::var("LINE_CHANNEL_SECRET").ok()?;
        if tok.trim().is_empty() || sec.trim().is_empty() {
            return None;
        }
        let base = std::env::var("LINE_API_BASE")
            .ok()
            .filter(|s| !s.trim().is_empty());
        Some(Self::new(tok.trim(), sec.trim(), base))
    }

    /// Compute `X-Line-Signature` (`base64(HMAC-SHA256(channel_secret, body))`).
    pub fn compute_signature(&self, body: &[u8]) -> String {
        BASE64_STD.encode(hmac_sha256(self.channel_secret.as_bytes(), body))
    }

    pub fn verify_signature(&self, body: &[u8], header_sig: &str) -> bool {
        let expected = self.compute_signature(body);
        constant_time_eq(header_sig.trim().as_bytes(), expected.as_bytes())
    }

    pub fn parse_webhook(payload: &Value) -> Vec<MessageEvent> {
        let mut out = Vec::new();
        let Some(events) = payload.get("events").and_then(Value::as_array) else {
            return out;
        };
        for ev in events {
            if ev.get("type").and_then(Value::as_str) != Some("message") {
                continue;
            }
            let Some(msg) = ev.get("message") else {
                continue;
            };
            let Some(text) = msg.get("text").and_then(Value::as_str) else {
                continue;
            };
            let mid = msg
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("ln0")
                .to_string();
            let src = ev.get("source");
            let src_type = src
                .and_then(|s| s.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("user");
            let user_id = src
                .and_then(|s| s.get("userId"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let chat_id = match src_type {
                "group" => src.and_then(|s| s.get("groupId")).and_then(Value::as_str),
                "room" => src.and_then(|s| s.get("roomId")).and_then(Value::as_str),
                _ => user_id.as_deref(),
            }
            .unwrap_or("unknown")
            .to_string();

            let mut source = SessionSource::new(Platform::Line, chat_id);
            source.chat_type = if src_type == "user" { "dm" } else { "group" }.to_string();
            source.user_id = user_id;
            source.message_id = Some(mid.clone());

            let mut metadata = HashMap::new();
            if let Some(rt) = ev.get("replyToken").and_then(Value::as_str) {
                metadata.insert("reply_token".to_string(), Value::String(rt.to_string()));
            }
            out.push(MessageEvent {
                message_id: mid,
                text: text.to_string(),
                message_type: MessageType::Text,
                source,
                metadata,
                attachments: Vec::new(),
            });
        }
        out
    }
}

#[async_trait]
impl PlatformAdapter for LineAdapter {
    fn platform(&self) -> Platform {
        Platform::Line
    }

    fn max_message_length(&self) -> usize {
        5000
    }

    fn handle_webhook(
        &self,
        _method: &str,
        _query: &str,
        headers: &HashMap<String, String>,
        body: &[u8],
    ) -> Result<crate::adapter::WebhookDispatchResult, String> {
        let sig = headers
            .get("x-line-signature")
            .map(String::as_str)
            .unwrap_or("");
        if !self.verify_signature(body, sig) {
            return Err("invalid X-Line-Signature".to_string());
        }
        let val: Value = serde_json::from_slice(body).map_err(|e| format!("LINE JSON: {e}"))?;
        let events = Self::parse_webhook(&val);
        Ok(crate::adapter::WebhookDispatchResult {
            http_status: 200,
            content_type: "application/json".to_string(),
            response_body: r#"{"ok":true}"#.to_string(),
            events,
        })
    }

    async fn connect(&self) -> Result<(), String> {
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), String> {
        Ok(())
    }

    async fn send(
        &self,
        chat_id: &str,
        content: &str,
        metadata: Option<&Value>,
    ) -> Result<SendResult, String> {
        let reply_token = metadata.and_then(|m| m.get("reply_token").and_then(Value::as_str));
        let chunks = self.chunk_message(content);
        let messages: Vec<Value> = chunks
            .into_iter()
            .take(5)
            .map(|c| json!({ "type": "text", "text": c }))
            .collect();

        let (url, body) = if let Some(rt) = reply_token {
            (
                format!("{}/v2/bot/message/reply", self.api_base),
                json!({ "replyToken": rt, "messages": messages }),
            )
        } else {
            (
                format!("{}/v2/bot/message/push", self.api_base),
                json!({ "to": chat_id, "messages": messages }),
            )
        };

        let resp = self
            .client
            .post(&url)
            .bearer_auth(&self.channel_access_token)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("line send failed: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            return Ok(SendResult::err(format!("HTTP {status}: {txt}")));
        }
        Ok(SendResult::ok("line_ok"))
    }
}
