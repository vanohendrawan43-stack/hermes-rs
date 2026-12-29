//! Mattermost WebSocket `/api/v4/websocket` + REST `/api/v4/posts` adapter mirrored from
//! `./reference/hermes-agent/plugins/platforms/mattermost/`.
//!
//! - Env vars: `MATTERMOST_URL`, `MATTERMOST_TOKEN`
//! - WS: `authentication_challenge` + `posted` event parsing
//! - REST: `POST /api/v4/posts` with `root_id` threading

use std::collections::HashMap;

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use crate::platforms::build_http_client;
use crate::session::{Platform, SessionSource};

pub struct MattermostAdapter {
    base_url: String,
    token: String,
    ws_url_override: Option<String>,
    client: reqwest::Client,
}

impl MattermostAdapter {
    pub fn new(
        base_url: impl Into<String>,
        token: impl Into<String>,
        ws_url_override: Option<String>,
    ) -> Self {
        let base = base_url.into().trim_end_matches('/').to_string();
        let client = build_http_client(&base);
        Self {
            base_url: base,
            token: token.into(),
            ws_url_override,
            client,
        }
    }

    pub fn from_env() -> Option<Self> {
        let url = std::env::var("MATTERMOST_URL").ok()?;
        let tok = std::env::var("MATTERMOST_TOKEN").ok()?;
        if url.trim().is_empty() || tok.trim().is_empty() {
            return None;
        }
        Some(Self::new(url.trim(), tok.trim(), None))
    }

    pub fn websocket_url(&self) -> String {
        if let Some(ref ov) = self.ws_url_override {
            return ov.clone();
        }
        let ws_base = if let Some(rest) = self.base_url.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = self.base_url.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            self.base_url.clone()
        };
        format!("{ws_base}/api/v4/websocket")
    }

    /// Connect to Mattermost WS, send `authentication_challenge`, and read up to `max_events` `posted` events.
    pub async fn receive_ws_events(&self, max_events: usize) -> Result<Vec<MessageEvent>, String> {
        let (mut ws, _) = connect_async(self.websocket_url())
            .await
            .map_err(|e| format!("mattermost ws connect failed: {e}"))?;

        let auth = json!({
            "seq": 1,
            "action": "authentication_challenge",
            "data": { "token": self.token }
        });
        ws.send(WsMessage::Text(auth.to_string().into()))
            .await
            .map_err(|e| format!("mattermost auth send failed: {e}"))?;

        let mut events = Vec::new();
        while let Some(Ok(msg)) = ws.next().await {
            let WsMessage::Text(txt) = msg else { continue };
            let Ok(frame) = serde_json::from_str::<Value>(&txt) else {
                continue;
            };
            if frame.get("event").and_then(Value::as_str) == Some("posted")
                && let Some(ev) = Self::parse_posted_event(&frame)
            {
                events.push(ev);
                if events.len() >= max_events {
                    break;
                }
            }
        }
        let _ = ws.send(WsMessage::Close(None)).await;
        Ok(events)
    }

    pub fn parse_posted_event(frame: &Value) -> Option<MessageEvent> {
        let data = frame.get("data")?;
        let post_val: Value = match data.get("post") {
            Some(Value::String(s)) => serde_json::from_str(s).ok()?,
            Some(v) => v.clone(),
            None => return None,
        };
        let message = post_val.get("message").and_then(Value::as_str)?.to_string();
        let channel_id = post_val
            .get("channel_id")
            .and_then(Value::as_str)?
            .to_string();
        let post_id = post_val
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("0")
            .to_string();
        let root_id = post_val
            .get("root_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let mut source = SessionSource::new(Platform::Mattermost, channel_id);
        source.chat_type = match data.get("channel_type").and_then(Value::as_str) {
            Some("D") => "dm".to_string(),
            _ => "group".to_string(),
        };
        source.user_id = post_val
            .get("user_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        source.thread_id = root_id;
        source.message_id = Some(post_id.clone());

        Some(MessageEvent {
            message_id: post_id,
            text: message,
            message_type: MessageType::Text,
            source,
            metadata: HashMap::new(),
            attachments: Vec::new(),
        })
    }
}

#[async_trait]
impl PlatformAdapter for MattermostAdapter {
    fn platform(&self) -> Platform {
        Platform::Mattermost
    }

    fn max_message_length(&self) -> usize {
        16_383
    }

    fn is_polling_adapter(&self) -> bool {
        true
    }

    async fn poll_inbound(&self, _timeout_secs: u64) -> Result<Vec<MessageEvent>, String> {
        self.receive_ws_events(1).await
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
        let root_id = metadata.and_then(|m| {
            m.get("root_id")
                .or_else(|| m.get("thread_id"))
                .and_then(Value::as_str)
        });
        let chunks = self.chunk_message(content);
        let mut last_id = None;
        for chunk in chunks {
            let mut body = json!({
                "channel_id": chat_id,
                "message": chunk,
            });
            if let Some(rid) = root_id {
                body["root_id"] = json!(rid);
            }
            let resp = self
                .client
                .post(format!("{}/api/v4/posts", self.base_url))
                .bearer_auth(&self.token)
                .json(&body)
                .send()
                .await
                .map_err(|e| format!("mattermost /api/v4/posts failed: {e}"))?;
            if !resp.status().is_success() {
                let status = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                return Ok(SendResult::err(format!("HTTP {status}: {txt}")));
            }
            let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if let Some(id) = val.get("id").and_then(Value::as_str) {
                last_id = Some(id.to_string());
            }
        }
        Ok(SendResult {
            success: true,
            message_id: last_id,
            error: None,
        })
    }
}
