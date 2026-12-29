//! Microsoft Teams Bot Framework adapter mirrored from
//! `./reference/hermes-agent/plugins/platforms/teams/`.
//!
//! - Env vars: `TEAMS_CLIENT_ID`, `TEAMS_CLIENT_SECRET`, `TEAMS_TENANT_ID`
//! - Bot Framework activity webhook parser + OAuth2 client-credentials token fetch
//!   + Bot Connector REST reply (`POST {serviceUrl}/v3/conversations/{conv_id}/activities`)

use std::collections::HashMap;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use crate::platforms::build_http_client;
use crate::session::{Platform, SessionSource};

pub struct TeamsAdapter {
    client_id: String,
    client_secret: String,
    tenant_id: String,
    token_url: String,
    default_service_url: String,
    client: reqwest::Client,
    cached_token: Mutex<Option<String>>,
}

impl TeamsAdapter {
    pub fn new(
        client_id: impl Into<String>,
        client_secret: impl Into<String>,
        tenant_id: impl Into<String>,
        token_url_override: Option<String>,
        service_url_override: Option<String>,
    ) -> Self {
        let tid = tenant_id.into();
        let token_url = token_url_override.unwrap_or_else(|| {
            format!("https://login.microsoftonline.com/{tid}/oauth2/v2.0/token")
        });
        let service_url = service_url_override
            .unwrap_or_else(|| "https://smba.trafficmanager.net/amer".to_string())
            .trim_end_matches('/')
            .to_string();
        let client = build_http_client(&token_url);
        Self {
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            tenant_id: tid,
            token_url,
            default_service_url: service_url,
            client,
            cached_token: Mutex::new(None),
        }
    }

    pub fn from_env() -> Option<Self> {
        let cid = std::env::var("TEAMS_CLIENT_ID").ok()?;
        let sec = std::env::var("TEAMS_CLIENT_SECRET").ok()?;
        if cid.trim().is_empty() || sec.trim().is_empty() {
            return None;
        }
        let tid = std::env::var("TEAMS_TENANT_ID")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "botframework.com".to_string());
        Some(Self::new(cid.trim(), sec.trim(), tid, None, None))
    }

    pub fn tenant_id(&self) -> &str {
        &self.tenant_id
    }

    /// Fetch an OAuth2 client-credentials Bot Framework access token.
    pub async fn fetch_access_token(&self) -> Result<String, String> {
        let resp = self
            .client
            .post(&self.token_url)
            .form(&[
                ("grant_type", "client_credentials"),
                ("client_id", self.client_id.as_str()),
                ("client_secret", self.client_secret.as_str()),
                ("scope", "https://api.botframework.com/.default"),
            ])
            .send()
            .await
            .map_err(|e| format!("teams token fetch failed: {e}"))?;
        let val: Value = resp.json().await.map_err(|e| e.to_string())?;
        let token = val
            .get("access_token")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("teams token response missing access_token: {val}"))?
            .to_string();
        *self.cached_token.lock() = Some(token.clone());
        Ok(token)
    }

    pub fn parse_activity(activity: &Value) -> Option<MessageEvent> {
        if activity.get("type").and_then(Value::as_str) != Some("message") {
            return None;
        }
        let text = activity.get("text").and_then(Value::as_str)?.to_string();
        let conv = activity.get("conversation")?;
        let conv_id = conv.get("id").and_then(Value::as_str)?.to_string();
        let mid = activity
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("tm0")
            .to_string();
        let conv_type = conv
            .get("conversationType")
            .and_then(Value::as_str)
            .unwrap_or("personal");

        let mut source = SessionSource::new(Platform::Teams, conv_id);
        source.chat_type = if conv_type == "personal" {
            "dm"
        } else {
            "group"
        }
        .to_string();
        source.user_id = activity
            .get("from")
            .and_then(|f| f.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string);
        source.message_id = Some(mid.clone());

        let mut metadata = HashMap::new();
        if let Some(su) = activity.get("serviceUrl").and_then(Value::as_str) {
            metadata.insert("service_url".to_string(), Value::String(su.to_string()));
        }
        Some(MessageEvent {
            message_id: mid,
            text,
            message_type: MessageType::Text,
            source,
            metadata,
            attachments: Vec::new(),
        })
    }
}

#[async_trait]
impl PlatformAdapter for TeamsAdapter {
    fn platform(&self) -> Platform {
        Platform::Teams
    }

    fn max_message_length(&self) -> usize {
        28_000
    }

    fn handle_webhook(
        &self,
        _method: &str,
        _query: &str,
        _headers: &HashMap<String, String>,
        body: &[u8],
    ) -> Result<crate::adapter::WebhookDispatchResult, String> {
        let val: Value = serde_json::from_slice(body).map_err(|e| format!("Teams JSON: {e}"))?;
        let events = Self::parse_activity(&val).into_iter().collect();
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
        let cached = self.cached_token.lock().clone();
        let token = match cached {
            Some(t) => t,
            None => self.fetch_access_token().await?,
        };
        let service_url = metadata
            .and_then(|m| m.get("service_url").and_then(Value::as_str))
            .unwrap_or(&self.default_service_url)
            .trim_end_matches('/');
        let url = format!("{service_url}/v3/conversations/{chat_id}/activities");
        let chunks = self.chunk_message(content);
        let mut last_id = None;
        for chunk in chunks {
            let resp = self
                .client
                .post(&url)
                .bearer_auth(&token)
                .json(&json!({
                    "type": "message",
                    "text": chunk,
                }))
                .send()
                .await
                .map_err(|e| format!("teams send failed: {e}"))?;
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
