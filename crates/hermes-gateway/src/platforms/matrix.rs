//! Matrix Client-Server API v3 adapter mirrored from
//! `./reference/hermes-agent/plugins/platforms/matrix/`.
//!
//! - Env vars: `MATRIX_HOMESERVER`, `MATRIX_ACCESS_TOKEN`
//! - Inbound: `GET /_matrix/client/v3/sync` (`since` token tracking)
//! - Outbound: `PUT /_matrix/client/v3/rooms/{room_id}/send/m.room.message/{txn_id}`
//!   sending `m.text` + `org.matrix.custom.html`

use std::collections::HashMap;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use crate::platforms::build_http_client;
use crate::session::{Platform, SessionSource};

pub struct MatrixAdapter {
    homeserver: String,
    access_token: String,
    client: reqwest::Client,
    next_batch: Mutex<Option<String>>,
}

impl MatrixAdapter {
    pub fn new(homeserver: impl Into<String>, access_token: impl Into<String>) -> Self {
        let base = homeserver.into().trim_end_matches('/').to_string();
        let client = build_http_client(&base);
        Self {
            homeserver: base,
            access_token: access_token.into(),
            client,
            next_batch: Mutex::new(None),
        }
    }

    pub fn from_env() -> Option<Self> {
        let hs = std::env::var("MATRIX_HOMESERVER").ok()?;
        let tok = std::env::var("MATRIX_ACCESS_TOKEN").ok()?;
        if hs.trim().is_empty() || tok.trim().is_empty() {
            return None;
        }
        Some(Self::new(hs.trim(), tok.trim()))
    }

    /// Perform one `/_matrix/client/v3/sync` call and return all new `m.room.message` events.
    pub async fn sync_once(&self, timeout_ms: u64) -> Result<Vec<MessageEvent>, String> {
        let since = self.next_batch.lock().clone();
        let mut url = format!(
            "{}/_matrix/client/v3/sync?timeout={timeout_ms}",
            self.homeserver
        );
        if let Some(s) = since {
            url.push_str(&format!("&since={s}"));
        }
        let resp = self
            .client
            .get(&url)
            .bearer_auth(&self.access_token)
            .send()
            .await
            .map_err(|e| format!("matrix sync failed: {e}"))?;
        let val: Value = resp
            .json()
            .await
            .map_err(|e| format!("matrix sync JSON parse failed: {e}"))?;
        if let Some(nb) = val.get("next_batch").and_then(Value::as_str) {
            *self.next_batch.lock() = Some(nb.to_string());
        }
        Ok(Self::parse_sync_response(&val))
    }

    pub fn parse_sync_response(val: &Value) -> Vec<MessageEvent> {
        let mut out = Vec::new();
        let Some(join) = val
            .get("rooms")
            .and_then(|r| r.get("join"))
            .and_then(Value::as_object)
        else {
            return out;
        };
        for (room_id, room_data) in join {
            let Some(events) = room_data
                .get("timeline")
                .and_then(|t| t.get("events"))
                .and_then(Value::as_array)
            else {
                continue;
            };
            for ev in events {
                if ev.get("type").and_then(Value::as_str) != Some("m.room.message") {
                    continue;
                }
                let Some(body) = ev
                    .get("content")
                    .and_then(|c| c.get("body"))
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                let event_id = ev
                    .get("event_id")
                    .and_then(Value::as_str)
                    .unwrap_or("0")
                    .to_string();
                let sender = ev.get("sender").and_then(Value::as_str).map(str::to_string);

                let mut source = SessionSource::new(Platform::Matrix, room_id.clone());
                source.chat_type = "group".to_string();
                source.user_id = sender;
                source.message_id = Some(event_id.clone());
                out.push(MessageEvent {
                    message_id: event_id,
                    text: body.to_string(),
                    message_type: MessageType::Text,
                    source,
                    metadata: HashMap::new(),
                    attachments: Vec::new(),
                });
            }
        }
        out
    }

    fn markdown_to_simple_html(text: &str) -> String {
        let escaped = text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        escaped.replace('\n', "<br/>")
    }
}

#[async_trait]
impl PlatformAdapter for MatrixAdapter {
    fn platform(&self) -> Platform {
        Platform::Matrix
    }

    fn max_message_length(&self) -> usize {
        16_384
    }

    fn is_polling_adapter(&self) -> bool {
        true
    }

    async fn poll_inbound(&self, timeout_secs: u64) -> Result<Vec<MessageEvent>, String> {
        self.sync_once(timeout_secs.saturating_mul(1000)).await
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
        let chunks = self.chunk_message(content);
        let mut last_id = None;
        for chunk in chunks {
            let txn_id = Uuid::new_v4().simple().to_string();
            let url = format!(
                "{}/_matrix/client/v3/rooms/{chat_id}/send/m.room.message/{txn_id}",
                self.homeserver
            );
            let resp = self
                .client
                .put(&url)
                .bearer_auth(&self.access_token)
                .json(&json!({
                    "msgtype": "m.text",
                    "body": chunk,
                    "format": "org.matrix.custom.html",
                    "formatted_body": Self::markdown_to_simple_html(&chunk),
                }))
                .send()
                .await
                .map_err(|e| format!("matrix send failed: {e}"))?;
            if !resp.status().is_success() {
                let status = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                return Ok(SendResult::err(format!("HTTP {status}: {txt}")));
            }
            let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if let Some(eid) = val.get("event_id").and_then(Value::as_str) {
                last_id = Some(eid.to_string());
            }
        }
        Ok(SendResult {
            success: true,
            message_id: last_id,
            error: None,
        })
    }
}
