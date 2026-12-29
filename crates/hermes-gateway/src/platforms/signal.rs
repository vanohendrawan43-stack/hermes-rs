//! Signal (`signal-cli-rest-api`) adapter mirrored from
//! `./reference/hermes-agent/plugins/platforms/signal/`.
//!
//! - Env vars: `SIGNAL_HTTP_URL`, `SIGNAL_ACCOUNT`
//! - Inbound: `GET /v1/receive/{account}` polling + envelope parser (DM & group)
//! - Outbound: `POST /v2/send`

use std::collections::HashMap;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use crate::platforms::build_http_client;
use crate::session::{Platform, SessionSource};

pub struct SignalAdapter {
    http_url: String,
    account: String,
    client: reqwest::Client,
}

impl SignalAdapter {
    pub fn new(http_url: impl Into<String>, account: impl Into<String>) -> Self {
        let base = http_url.into().trim_end_matches('/').to_string();
        let client = build_http_client(&base);
        Self {
            http_url: base,
            account: account.into(),
            client,
        }
    }

    pub fn from_env() -> Option<Self> {
        let url = std::env::var("SIGNAL_HTTP_URL").ok()?;
        let acc = std::env::var("SIGNAL_ACCOUNT").ok()?;
        if url.trim().is_empty() || acc.trim().is_empty() {
            return None;
        }
        Some(Self::new(url.trim(), acc.trim()))
    }

    /// Poll `GET /v1/receive/{account}` for new Signal messages.
    pub async fn poll_messages(&self) -> Result<Vec<MessageEvent>, String> {
        let url = format!("{}/v1/receive/{}", self.http_url, self.account);
        let resp = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("signal receive failed: {e}"))?;
        let val: Value = resp
            .json()
            .await
            .map_err(|e| format!("signal receive JSON parse failed: {e}"))?;
        let Some(arr) = val.as_array() else {
            return Ok(Vec::new());
        };
        Ok(arr.iter().filter_map(Self::parse_envelope).collect())
    }

    pub fn parse_envelope(item: &Value) -> Option<MessageEvent> {
        let env = item.get("envelope")?;
        let data = env.get("dataMessage")?;
        let text = data.get("message").and_then(Value::as_str)?.to_string();
        let sender = env
            .get("sourceNumber")
            .or_else(|| env.get("source"))
            .and_then(Value::as_str)?
            .to_string();
        let sender_uuid = env
            .get("sourceUuid")
            .and_then(Value::as_str)
            .map(str::to_string);
        let ts = env
            .get("timestamp")
            .map(|v| v.to_string())
            .unwrap_or_else(|| "0".to_string());

        let group_id = data
            .get("groupInfo")
            .and_then(|g| g.get("groupId"))
            .and_then(Value::as_str)
            .map(str::to_string);

        let (chat_id, chat_type) = match group_id {
            Some(gid) => (format!("group.{gid}"), "group"),
            None => (sender.clone(), "dm"),
        };

        let mut source = SessionSource::new(Platform::Signal, chat_id);
        source.chat_type = chat_type.to_string();
        source.user_id = Some(sender);
        source.user_id_alt = sender_uuid;
        source.message_id = Some(ts.clone());

        Some(MessageEvent {
            message_id: ts,
            text,
            message_type: MessageType::Text,
            source,
            metadata: HashMap::new(),
            attachments: Vec::new(),
        })
    }
}

#[async_trait]
impl PlatformAdapter for SignalAdapter {
    fn platform(&self) -> Platform {
        Platform::Signal
    }

    fn max_message_length(&self) -> usize {
        4096
    }

    fn is_polling_adapter(&self) -> bool {
        true
    }

    async fn poll_inbound(&self, _timeout_secs: u64) -> Result<Vec<MessageEvent>, String> {
        self.poll_messages().await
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
        let mut last_ts = None;
        for chunk in chunks {
            let resp = self
                .client
                .post(format!("{}/v2/send", self.http_url))
                .json(&json!({
                    "number": self.account,
                    "recipients": [chat_id],
                    "message": chunk,
                }))
                .send()
                .await
                .map_err(|e| format!("signal /v2/send failed: {e}"))?;
            if !resp.status().is_success() {
                let status = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                return Ok(SendResult::err(format!("HTTP {status}: {txt}")));
            }
            let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if let Some(ts) = val.get("timestamp").map(|v| v.to_string()) {
                last_ts = Some(ts);
            }
        }
        Ok(SendResult {
            success: true,
            message_id: last_ts,
            error: None,
        })
    }
}
