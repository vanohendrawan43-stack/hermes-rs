//! BlueBubbles iMessage bridge adapter mirrored from
//! `./reference/hermes-agent/plugins/platforms/bluebubbles/`.
//!
//! - Env vars: `BLUEBUBBLES_SERVER_URL`, `BLUEBUBBLES_PASSWORD`
//! - Webhook event parser (`new-message`) + REST `POST /api/v1/message/text?password=...`

use std::collections::HashMap;

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use crate::platforms::build_http_client;
use crate::session::{Platform, SessionSource};

pub struct BlueBubblesAdapter {
    server_url: String,
    password: String,
    client: reqwest::Client,
}

impl BlueBubblesAdapter {
    pub fn new(server_url: impl Into<String>, password: impl Into<String>) -> Self {
        let base = server_url.into().trim_end_matches('/').to_string();
        let client = build_http_client(&base);
        Self {
            server_url: base,
            password: password.into(),
            client,
        }
    }

    pub fn from_env() -> Option<Self> {
        let url = std::env::var("BLUEBUBBLES_SERVER_URL").ok()?;
        let pw = std::env::var("BLUEBUBBLES_PASSWORD").ok()?;
        if url.trim().is_empty() || pw.trim().is_empty() {
            return None;
        }
        Some(Self::new(url.trim(), pw.trim()))
    }

    pub fn parse_webhook(payload: &Value) -> Option<MessageEvent> {
        if payload.get("type").and_then(Value::as_str) != Some("new-message") {
            return None;
        }
        let data = payload.get("data")?;
        if data
            .get("isFromMe")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return None;
        }
        let text = data.get("text").and_then(Value::as_str)?.to_string();
        let guid = data
            .get("guid")
            .and_then(Value::as_str)
            .unwrap_or("bb0")
            .to_string();
        let chat_guid = data
            .get("chats")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|c| c.get("guid"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                data.get("chatGuid")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })?;
        let sender = data
            .get("handle")
            .and_then(|h| h.get("address"))
            .and_then(Value::as_str)
            .map(str::to_string);

        let mut source = SessionSource::new(Platform::Bluebubbles, chat_guid.clone());
        source.chat_type = if chat_guid.contains(";+;") {
            "group"
        } else {
            "dm"
        }
        .to_string();
        source.user_id = sender;
        source.message_id = Some(guid.clone());
        Some(MessageEvent {
            message_id: guid,
            text,
            message_type: MessageType::Text,
            source,
            metadata: HashMap::new(),
            attachments: Vec::new(),
        })
    }
}

#[async_trait]
impl PlatformAdapter for BlueBubblesAdapter {
    fn platform(&self) -> Platform {
        Platform::Bluebubbles
    }

    fn max_message_length(&self) -> usize {
        4096
    }

    async fn connect(&self) -> Result<(), String> {
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), String> {
        Ok(())
    }

    fn handle_webhook(
        &self,
        _method: &str,
        _query: &str,
        _headers: &std::collections::HashMap<String, String>,
        body: &[u8],
    ) -> Result<crate::adapter::WebhookDispatchResult, String> {
        let val: Value =
            serde_json::from_slice(body).map_err(|e| format!("bluebubbles webhook JSON: {e}"))?;
        let events = Self::parse_webhook(&val).into_iter().collect();
        Ok(crate::adapter::WebhookDispatchResult {
            http_status: 200,
            content_type: "application/json".to_string(),
            response_body: r#"{"ok":true}"#.to_string(),
            events,
        })
    }

    async fn send(
        &self,
        chat_id: &str,
        content: &str,
        _metadata: Option<&Value>,
    ) -> Result<SendResult, String> {
        let chunks = self.chunk_message(content);
        let mut last_guid = None;
        let url = format!(
            "{}/api/v1/message/text?password={}",
            self.server_url, self.password
        );
        for chunk in chunks {
            let temp_guid = format!("temp-{}", Uuid::new_v4().simple());
            let resp = self
                .client
                .post(&url)
                .json(&json!({
                    "chatGuid": chat_id,
                    "tempGuid": temp_guid,
                    "message": chunk,
                }))
                .send()
                .await
                .map_err(|e| {
                    hermes_types::redaction::sanitize_error_text(&format!(
                        "bluebubbles send failed: {e}"
                    ))
                })?;
            if !resp.status().is_success() {
                let status = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                return Ok(SendResult::err(format!("HTTP {status}: {txt}")));
            }
            let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if let Some(g) = val
                .get("data")
                .and_then(|d| d.get("guid"))
                .and_then(Value::as_str)
            {
                last_guid = Some(g.to_string());
            }
        }
        Ok(SendResult {
            success: true,
            message_id: last_guid,
            error: None,
        })
    }
}
