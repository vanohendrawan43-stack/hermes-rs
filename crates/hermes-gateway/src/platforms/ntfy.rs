//! ntfy pub/sub notification adapter mirrored from
//! `./reference/hermes-agent/plugins/platforms/ntfy/`.
//!
//! - Env vars: `NTFY_TOPIC`, `NTFY_SERVER_URL`, `NTFY_TOKEN`, `NTFY_PUBLISH_TOPIC`
//! - NDJSON/SSE subscribe parser + HTTP publish (title, priority, tags, bearer auth)

use std::collections::HashMap;

use async_trait::async_trait;
use serde_json::Value;

use crate::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use crate::platforms::build_http_client;
use crate::session::{Platform, SessionSource};

pub const DEFAULT_NTFY_SERVER: &str = "https://ntfy.sh";

pub struct NtfyAdapter {
    server_url: String,
    topic: String,
    publish_topic: Option<String>,
    token: Option<String>,
    client: reqwest::Client,
}

impl NtfyAdapter {
    pub fn new(
        server_url: Option<String>,
        topic: impl Into<String>,
        publish_topic: Option<String>,
        token: Option<String>,
    ) -> Self {
        let base = server_url
            .unwrap_or_else(|| DEFAULT_NTFY_SERVER.to_string())
            .trim_end_matches('/')
            .to_string();
        let client = build_http_client(&base);
        Self {
            server_url: base,
            topic: topic.into(),
            publish_topic,
            token,
            client,
        }
    }

    pub fn from_env() -> Option<Self> {
        let topic = std::env::var("NTFY_TOPIC").ok()?;
        if topic.trim().is_empty() {
            return None;
        }
        let server = std::env::var("NTFY_SERVER_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let pub_topic = std::env::var("NTFY_PUBLISH_TOPIC")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let tok = std::env::var("NTFY_TOKEN")
            .ok()
            .filter(|s| !s.trim().is_empty());
        Some(Self::new(server, topic.trim(), pub_topic, tok))
    }

    /// Parse a single NDJSON / SSE `data:` line from ntfy `/{topic}/json` or `/{topic}/sse`.
    pub fn parse_stream_line(line: &str) -> Option<MessageEvent> {
        let trimmed = line.trim();
        let json_str = trimmed
            .strip_prefix("data:")
            .map(str::trim)
            .unwrap_or(trimmed);
        let val: Value = serde_json::from_str(json_str).ok()?;
        if val.get("event").and_then(Value::as_str) != Some("message") {
            return None;
        }
        let msg = val.get("message").and_then(Value::as_str)?.to_string();
        let topic = val.get("topic").and_then(Value::as_str)?.to_string();
        let id = val
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("ntfy0")
            .to_string();

        let mut source = SessionSource::new(Platform::Ntfy, topic.clone());
        source.chat_type = "channel".to_string();
        source.user_id = Some(topic);
        source.message_id = Some(id.clone());
        Some(MessageEvent {
            message_id: id,
            text: msg,
            message_type: MessageType::Text,
            source,
            metadata: HashMap::new(),
            attachments: Vec::new(),
        })
    }

    pub async fn poll_recent(&self) -> Result<Vec<MessageEvent>, String> {
        let url = format!("{}/{}/json?poll=1", self.server_url, self.topic);
        let mut req = self.client.get(&url);
        if let Some(ref tok) = self.token {
            req = req.bearer_auth(tok);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("ntfy poll failed: {e}"))?;
        let text = resp.text().await.map_err(|e| e.to_string())?;
        Ok(text.lines().filter_map(Self::parse_stream_line).collect())
    }
}

#[async_trait]
impl PlatformAdapter for NtfyAdapter {
    fn platform(&self) -> Platform {
        Platform::Ntfy
    }

    fn max_message_length(&self) -> usize {
        4096
    }

    fn is_polling_adapter(&self) -> bool {
        true
    }

    async fn poll_inbound(&self, _timeout_secs: u64) -> Result<Vec<MessageEvent>, String> {
        self.poll_recent().await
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
        let target_topic = if !chat_id.is_empty() {
            chat_id
        } else {
            self.publish_topic.as_deref().unwrap_or(&self.topic)
        };
        let url = format!("{}/{target_topic}", self.server_url);
        let mut req = self.client.post(&url).body(content.to_string());
        if let Some(ref tok) = self.token {
            req = req.bearer_auth(tok);
        }
        if let Some(meta) = metadata {
            if let Some(title) = meta.get("title").and_then(Value::as_str) {
                req = req.header("Title", title);
            }
            if let Some(prio) = meta.get("priority").and_then(Value::as_str) {
                req = req.header("Priority", prio);
            }
            if let Some(tags) = meta.get("tags").and_then(Value::as_str) {
                req = req.header("Tags", tags);
            }
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("ntfy publish failed: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            return Ok(SendResult::err(format!("HTTP {status}: {txt}")));
        }
        let val: Value = resp.json().await.unwrap_or_default();
        let id = val
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("ntfy_ok")
            .to_string();
        Ok(SendResult::ok(id))
    }
}
