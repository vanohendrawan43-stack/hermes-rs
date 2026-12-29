//! Google Chat webhook/event parser & REST space/thread reply adapter mirrored from
//! `./reference/hermes-agent/plugins/platforms/google_chat/`.
//!
//! - Env vars: `GOOGLE_CHAT_ACCESS_TOKEN` / `GOOGLE_CHAT_SERVICE_ACCOUNT_JSON` / `GOOGLE_CHAT_API_BASE`

use std::collections::HashMap;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use crate::platforms::build_http_client;
use crate::session::{Platform, SessionSource};

pub const DEFAULT_GOOGLE_CHAT_API_BASE: &str = "https://chat.googleapis.com/v1";

pub struct GoogleChatAdapter {
    access_token: String,
    api_base: String,
    client: reqwest::Client,
}

impl GoogleChatAdapter {
    pub fn new(access_token: impl Into<String>, api_base: Option<String>) -> Self {
        let base = api_base
            .unwrap_or_else(|| DEFAULT_GOOGLE_CHAT_API_BASE.to_string())
            .trim_end_matches('/')
            .to_string();
        let client = build_http_client(&base);
        Self {
            access_token: access_token.into(),
            api_base: base,
            client,
        }
    }

    pub fn from_env() -> Option<Self> {
        let tok = std::env::var("GOOGLE_CHAT_ACCESS_TOKEN")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("GOOGLE_CHAT_SERVICE_ACCOUNT_JSON")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })?;
        let base = std::env::var("GOOGLE_CHAT_API_BASE")
            .ok()
            .filter(|s| !s.trim().is_empty());
        Some(Self::new(tok.trim(), base))
    }

    pub fn parse_event(payload: &Value) -> Option<MessageEvent> {
        if payload.get("type").and_then(Value::as_str) != Some("MESSAGE") {
            return None;
        }
        let msg = payload.get("message")?;
        let text = msg
            .get("argumentText")
            .or_else(|| msg.get("text"))
            .and_then(Value::as_str)?
            .trim()
            .to_string();
        let space = payload
            .get("space")
            .and_then(|s| s.get("name"))
            .and_then(Value::as_str)?
            .to_string();
        let space_type = payload
            .get("space")
            .and_then(|s| s.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("DM");
        let thread_name = msg
            .get("thread")
            .and_then(|t| t.get("name"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let mid = msg
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("gc0")
            .to_string();

        let mut source = SessionSource::new(Platform::GoogleChat, space);
        source.chat_type = if space_type == "DM" { "dm" } else { "group" }.to_string();
        source.user_id = msg
            .get("sender")
            .and_then(|s| s.get("name"))
            .and_then(Value::as_str)
            .map(str::to_string);
        source.thread_id = thread_name;
        source.message_id = Some(mid.clone());
        Some(MessageEvent {
            message_id: mid,
            text,
            message_type: MessageType::Text,
            source,
            metadata: HashMap::new(),
            attachments: Vec::new(),
        })
    }
}

#[async_trait]
impl PlatformAdapter for GoogleChatAdapter {
    fn platform(&self) -> Platform {
        Platform::GoogleChat
    }

    fn max_message_length(&self) -> usize {
        4096
    }

    fn handle_webhook(
        &self,
        _method: &str,
        _query: &str,
        _headers: &HashMap<String, String>,
        body: &[u8],
    ) -> Result<crate::adapter::WebhookDispatchResult, String> {
        let val: Value =
            serde_json::from_slice(body).map_err(|e| format!("Google Chat JSON: {e}"))?;
        let events = Self::parse_event(&val).into_iter().collect();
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
        let thread_name = metadata.and_then(|m| m.get("thread_id").and_then(Value::as_str));
        let chunks = self.chunk_message(content);
        let mut last_name = None;
        let space = chat_id.trim_start_matches('/');
        let url = format!("{}/{space}/messages", self.api_base);
        for chunk in chunks {
            let mut body = json!({ "text": chunk });
            if let Some(tn) = thread_name {
                body["thread"] = json!({ "name": tn });
            }
            let resp = self
                .client
                .post(&url)
                .bearer_auth(&self.access_token)
                .json(&body)
                .send()
                .await
                .map_err(|e| format!("google_chat send failed: {e}"))?;
            if !resp.status().is_success() {
                let status = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                return Ok(SendResult::err(format!("HTTP {status}: {txt}")));
            }
            let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if let Some(n) = val.get("name").and_then(Value::as_str) {
                last_name = Some(n.to_string());
            }
        }
        Ok(SendResult {
            success: true,
            message_id: last_name,
            error: None,
        })
    }
}
