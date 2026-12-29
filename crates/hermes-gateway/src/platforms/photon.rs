//! Photon platform adapter mirrored from `./reference/hermes-agent/plugins/platforms/photon/`.
//!
//! - Env vars: `PHOTON_PROJECT_ID`, `PHOTON_API_URL`, `PHOTON_TOKEN`

use std::collections::HashMap;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use crate::platforms::build_http_client;
use crate::session::{Platform, SessionSource};

pub struct PhotonAdapter {
    project_id: String,
    api_url: String,
    token: Option<String>,
    client: reqwest::Client,
}

impl PhotonAdapter {
    pub fn new(
        project_id: impl Into<String>,
        api_url: impl Into<String>,
        token: Option<String>,
    ) -> Self {
        let base = api_url.into().trim_end_matches('/').to_string();
        let client = build_http_client(&base);
        Self {
            project_id: project_id.into(),
            api_url: base,
            token,
            client,
        }
    }

    pub fn from_env() -> Option<Self> {
        let pid = std::env::var("PHOTON_PROJECT_ID").ok()?;
        let url = std::env::var("PHOTON_API_URL").ok()?;
        if pid.trim().is_empty() || url.trim().is_empty() {
            return None;
        }
        let tok = std::env::var("PHOTON_TOKEN")
            .ok()
            .filter(|s| !s.trim().is_empty());
        Some(Self::new(pid.trim(), url.trim(), tok))
    }

    pub fn parse_event(ev: &Value) -> Option<MessageEvent> {
        let text = ev.get("text").and_then(Value::as_str)?.to_string();
        let chat_id = ev
            .get("chat_id")
            .or_else(|| ev.get("channel_id"))
            .and_then(Value::as_str)?
            .to_string();
        let id = ev
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("ph0")
            .to_string();
        let mut source = SessionSource::new(Platform::Photon, chat_id);
        source.chat_type = "dm".to_string();
        source.user_id = ev
            .get("sender_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        source.message_id = Some(id.clone());
        Some(MessageEvent {
            message_id: id,
            text,
            message_type: MessageType::Text,
            source,
            metadata: HashMap::new(),
            attachments: Vec::new(),
        })
    }
}

#[async_trait]
impl PlatformAdapter for PhotonAdapter {
    fn platform(&self) -> Platform {
        Platform::Photon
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
        let val: Value = serde_json::from_slice(body).map_err(|e| format!("Photon JSON: {e}"))?;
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
        let mut req = self
            .client
            .post(format!(
                "{}/projects/{}/messages",
                self.api_url, self.project_id
            ))
            .json(&json!({ "chat_id": chat_id, "text": content }));
        if let Some(ref tok) = self.token {
            req = req.bearer_auth(tok);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("photon send failed: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            return Ok(SendResult::err(format!("HTTP {status}: {txt}")));
        }
        let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
        let id = val
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("ph_ok")
            .to_string();
        Ok(SendResult::ok(id))
    }
}
