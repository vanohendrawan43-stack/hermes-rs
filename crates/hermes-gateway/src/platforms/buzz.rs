//! Buzz messaging adapter mirrored from `./reference/hermes-agent/plugins/platforms/buzz/`.
//!
//! - Env vars: `BUZZ_PRIVATE_KEY` (never logged), `BUZZ_RELAY_URL` (optional `BUZZ_CHANNEL`)

use std::collections::HashMap;

use async_trait::async_trait;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use crate::platforms::build_http_client;
use crate::session::{Platform, SessionSource};

pub struct BuzzAdapter {
    relay_url: String,
    private_key: String,
    client: reqwest::Client,
}

impl BuzzAdapter {
    pub fn new(relay_url: impl Into<String>, private_key: impl Into<String>) -> Self {
        let base = relay_url.into().trim_end_matches('/').to_string();
        let client = build_http_client(&base);
        Self {
            relay_url: base,
            private_key: private_key.into(),
            client,
        }
    }

    pub fn from_env() -> Option<Self> {
        let key = std::env::var("BUZZ_PRIVATE_KEY").ok()?;
        let url = std::env::var("BUZZ_RELAY_URL").ok()?;
        if key.trim().is_empty() || url.trim().is_empty() {
            return None;
        }
        Some(Self::new(url.trim(), key.trim()))
    }

    /// Derive a non-secret public fingerprint from `private_key` (never exposes raw `BUZZ_PRIVATE_KEY`).
    pub fn pubkey_fingerprint(&self) -> String {
        hex::encode(Sha256::digest(self.private_key.as_bytes()))[..16].to_string()
    }

    pub fn parse_event(ev: &Value) -> Option<MessageEvent> {
        let content = ev.get("content").and_then(Value::as_str)?.to_string();
        let channel = ev
            .get("channel")
            .or_else(|| ev.get("pubkey"))
            .and_then(Value::as_str)?
            .to_string();
        let id = ev
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("bz0")
            .to_string();
        let mut source = SessionSource::new(Platform::Buzz, channel);
        source.chat_type = "group".to_string();
        source.user_id = ev.get("pubkey").and_then(Value::as_str).map(str::to_string);
        source.message_id = Some(id.clone());
        Some(MessageEvent {
            message_id: id,
            text: content,
            message_type: MessageType::Text,
            source,
            metadata: HashMap::new(),
            attachments: Vec::new(),
        })
    }
}

#[async_trait]
impl PlatformAdapter for BuzzAdapter {
    fn platform(&self) -> Platform {
        Platform::Buzz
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
        let val: Value = serde_json::from_slice(body).map_err(|e| format!("Buzz JSON: {e}"))?;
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
        _metadata: Option<&Value>,
    ) -> Result<SendResult, String> {
        let resp = self
            .client
            .post(format!("{}/events", self.relay_url))
            .json(&json!({
                "channel": chat_id,
                "sender": self.pubkey_fingerprint(),
                "content": content,
            }))
            .send()
            .await
            .map_err(|e| format!("buzz send failed: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            return Ok(SendResult::err(format!("HTTP {status}: {txt}")));
        }
        let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
        let id = val
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("bz_ok")
            .to_string();
        Ok(SendResult::ok(id))
    }
}
