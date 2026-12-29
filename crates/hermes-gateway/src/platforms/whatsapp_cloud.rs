//! WhatsApp Cloud API (Meta Graph) adapter mirrored from
//! `./reference/hermes-agent/plugins/platforms/whatsapp_cloud/`.
//!
//! - Env vars: `WHATSAPP_CLOUD_ACCESS_TOKEN`, `WHATSAPP_CLOUD_PHONE_NUMBER_ID`,
//!   `WHATSAPP_CLOUD_APP_SECRET`, `WHATSAPP_CLOUD_VERIFY_TOKEN`
//! - Webhook: `GET` `hub.challenge` verification + `POST` HMAC-SHA256 `X-Hub-Signature-256`
//! - Outbound: `POST /{phone_number_id}/messages`

use std::collections::HashMap;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use crate::platforms::webhook::hmac_sha256;
use crate::platforms::{build_http_client, constant_time_eq};
use crate::session::{Platform, SessionSource};

pub const DEFAULT_WHATSAPP_GRAPH_BASE: &str = "https://graph.facebook.com/v21.0";

pub struct WhatsAppCloudAdapter {
    access_token: String,
    phone_number_id: String,
    app_secret: Option<String>,
    verify_token: Option<String>,
    api_base: String,
    client: reqwest::Client,
}

impl WhatsAppCloudAdapter {
    pub fn new(
        access_token: impl Into<String>,
        phone_number_id: impl Into<String>,
        app_secret: Option<String>,
        verify_token: Option<String>,
        api_base: Option<String>,
    ) -> Self {
        let base = api_base
            .unwrap_or_else(|| DEFAULT_WHATSAPP_GRAPH_BASE.to_string())
            .trim_end_matches('/')
            .to_string();
        let client = build_http_client(&base);
        Self {
            access_token: access_token.into(),
            phone_number_id: phone_number_id.into(),
            app_secret,
            verify_token,
            api_base: base,
            client,
        }
    }

    pub fn from_env() -> Option<Self> {
        let token = std::env::var("WHATSAPP_CLOUD_ACCESS_TOKEN").ok()?;
        let pid = std::env::var("WHATSAPP_CLOUD_PHONE_NUMBER_ID").ok()?;
        if token.trim().is_empty() || pid.trim().is_empty() {
            return None;
        }
        let secret = std::env::var("WHATSAPP_CLOUD_APP_SECRET")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let vtok = std::env::var("WHATSAPP_CLOUD_VERIFY_TOKEN")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let base = std::env::var("WHATSAPP_CLOUD_API_BASE")
            .ok()
            .filter(|s| !s.trim().is_empty());
        Some(Self::new(token.trim(), pid.trim(), secret, vtok, base))
    }

    /// Verify Meta webhook `GET` challenge (`hub.mode=subscribe`, `hub.verify_token`, `hub.challenge`).
    pub fn verify_challenge<'a>(
        &self,
        mode: &str,
        token: &str,
        challenge: &'a str,
    ) -> Result<&'a str, String> {
        if mode != "subscribe" {
            return Err("invalid hub.mode".to_string());
        }
        let expected = self
            .verify_token
            .as_deref()
            .ok_or_else(|| "WHATSAPP_CLOUD_VERIFY_TOKEN not configured".to_string())?;
        if !constant_time_eq(token.as_bytes(), expected.as_bytes()) {
            return Err("hub.verify_token mismatch".to_string());
        }
        Ok(challenge)
    }

    /// Verify Meta `X-Hub-Signature-256: sha256=<hex>` HMAC over raw request body.
    pub fn verify_signature(&self, body: &[u8], sig_header: &str) -> Result<(), String> {
        let secret = self
            .app_secret
            .as_deref()
            .ok_or_else(|| "WHATSAPP_CLOUD_APP_SECRET not configured".to_string())?;
        let sig_hex = sig_header
            .strip_prefix("sha256=")
            .ok_or_else(|| "missing sha256= prefix".to_string())?;
        let expected = hex::encode(hmac_sha256(secret.as_bytes(), body));
        if constant_time_eq(sig_hex.trim().as_bytes(), expected.as_bytes()) {
            Ok(())
        } else {
            Err("invalid WhatsApp Cloud HMAC signature".to_string())
        }
    }

    /// Parse a Meta WhatsApp Cloud webhook JSON payload into `MessageEvent`s.
    pub fn parse_webhook_payload(payload: &Value) -> Vec<MessageEvent> {
        let mut out = Vec::new();
        let Some(entries) = payload.get("entry").and_then(Value::as_array) else {
            return out;
        };
        for entry in entries {
            let Some(changes) = entry.get("changes").and_then(Value::as_array) else {
                continue;
            };
            for change in changes {
                let Some(val) = change.get("value") else {
                    continue;
                };
                let Some(msgs) = val.get("messages").and_then(Value::as_array) else {
                    continue;
                };
                for m in msgs {
                    let Some(from) = m.get("from").and_then(Value::as_str) else {
                        continue;
                    };
                    let text = m
                        .get("text")
                        .and_then(|t| t.get("body"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if text.is_empty() {
                        continue;
                    }
                    let mid = m
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("0")
                        .to_string();
                    let mut source = SessionSource::new(Platform::WhatsappCloud, from);
                    source.chat_type = "dm".to_string();
                    source.user_id = Some(from.to_string());
                    source.message_id = Some(mid.clone());
                    out.push(MessageEvent {
                        message_id: mid,
                        text,
                        message_type: MessageType::Text,
                        source,
                        metadata: HashMap::new(),
                        attachments: Vec::new(),
                    });
                }
            }
        }
        out
    }
}

#[async_trait]
impl PlatformAdapter for WhatsAppCloudAdapter {
    fn platform(&self) -> Platform {
        Platform::WhatsappCloud
    }

    fn max_message_length(&self) -> usize {
        4096
    }

    fn handle_webhook(
        &self,
        method: &str,
        query: &str,
        headers: &HashMap<String, String>,
        body: &[u8],
    ) -> Result<crate::adapter::WebhookDispatchResult, String> {
        if method.eq_ignore_ascii_case("GET") {
            let mut mode = "";
            let mut token = "";
            let mut challenge = "";
            for pair in query.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    match k {
                        "hub.mode" => mode = v,
                        "hub.verify_token" => token = v,
                        "hub.challenge" => challenge = v,
                        _ => {}
                    }
                }
            }
            let verified = self.verify_challenge(mode, token, challenge)?;
            return Ok(crate::adapter::WebhookDispatchResult {
                http_status: 200,
                content_type: "text/plain".to_string(),
                response_body: verified.to_string(),
                events: Vec::new(),
            });
        }
        if self.app_secret.is_some() {
            let sig = headers
                .get("x-hub-signature-256")
                .map(String::as_str)
                .unwrap_or("");
            self.verify_signature(body, sig)?;
        }
        let val: Value =
            serde_json::from_slice(body).map_err(|e| format!("whatsapp_cloud JSON: {e}"))?;
        let events = Self::parse_webhook_payload(&val);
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
        let chunks = self.chunk_message(content);
        let mut last_id = None;
        for chunk in chunks {
            let resp = self
                .client
                .post(format!(
                    "{}/{}/messages",
                    self.api_base, self.phone_number_id
                ))
                .bearer_auth(&self.access_token)
                .json(&json!({
                    "messaging_product": "whatsapp",
                    "to": chat_id,
                    "type": "text",
                    "text": { "body": chunk }
                }))
                .send()
                .await
                .map_err(|e| format!("whatsapp_cloud send failed: {e}"))?;
            if !resp.status().is_success() {
                let status = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                return Ok(SendResult::err(format!("HTTP {status}: {txt}")));
            }
            let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if let Some(id) = val
                .get("messages")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(|m| m.get("id"))
                .and_then(Value::as_str)
            {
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
