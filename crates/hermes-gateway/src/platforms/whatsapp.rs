//! WhatsApp Baileys Node.js bridge supervisor + HTTP/RPC client mirrored from
//! `./reference/hermes-agent/plugins/platforms/whatsapp/`.
//!
//! - Env vars: `WHATSAPP_ENABLED`, `WHATSAPP_BRIDGE_URL`, `WHATSAPP_BRIDGE_SCRIPT`, `WHATSAPP_NODE_BIN`
//! - Subprocess supervisor uses `kill_on_drop(true)` to prevent orphan Node.js processes.

use std::collections::HashMap;
use std::process::Stdio;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::process::{Child, Command};

use crate::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use crate::platforms::build_http_client;
use crate::session::{Platform, SessionSource};

pub const DEFAULT_WHATSAPP_BRIDGE_URL: &str = "http://127.0.0.1:3009";

pub struct WhatsAppBaileysAdapter {
    bridge_url: String,
    node_bin: String,
    bridge_script: Option<String>,
    client: reqwest::Client,
    child: Mutex<Option<Child>>,
}

impl WhatsAppBaileysAdapter {
    pub fn new(
        bridge_url: impl Into<String>,
        node_bin: Option<String>,
        bridge_script: Option<String>,
    ) -> Self {
        let url = bridge_url.into().trim_end_matches('/').to_string();
        let client = build_http_client(&url);
        Self {
            bridge_url: url,
            node_bin: node_bin.unwrap_or_else(|| "node".to_string()),
            bridge_script,
            client,
            child: Mutex::new(None),
        }
    }

    pub fn from_env() -> Option<Self> {
        let enabled = std::env::var("WHATSAPP_ENABLED").ok().unwrap_or_default();
        let url_env = std::env::var("WHATSAPP_BRIDGE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());
        if !matches!(enabled.to_ascii_lowercase().as_str(), "1" | "true" | "yes")
            && url_env.is_none()
        {
            return None;
        }
        let url = url_env.unwrap_or_else(|| DEFAULT_WHATSAPP_BRIDGE_URL.to_string());
        let node = std::env::var("WHATSAPP_NODE_BIN")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let script = std::env::var("WHATSAPP_BRIDGE_SCRIPT")
            .ok()
            .filter(|s| !s.trim().is_empty());
        Some(Self::new(url, node, script))
    }

    /// Spawn the managed Node.js Baileys bridge subprocess if `bridge_script` is configured.
    pub fn spawn_bridge(&self) -> Result<(), String> {
        let Some(ref script) = self.bridge_script else {
            return Ok(());
        };
        let mut guard = self.child.lock();
        if guard.is_some() {
            return Ok(());
        }
        let child = Command::new(&self.node_bin)
            .arg(script)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                format!(
                    "failed to spawn WhatsApp Baileys bridge '{}': {e}",
                    self.node_bin
                )
            })?;
        *guard = Some(child);
        Ok(())
    }

    pub fn parse_bridge_event(ev: &Value) -> Option<MessageEvent> {
        let jid = ev
            .get("chat_id")
            .or_else(|| ev.get("remoteJid"))
            .and_then(Value::as_str)?
            .to_string();
        let text = ev
            .get("text")
            .or_else(|| ev.get("body"))
            .and_then(Value::as_str)?
            .to_string();
        let mid = ev
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("wa0")
            .to_string();
        let is_group = jid.ends_with("@g.us");
        let mut source = SessionSource::new(Platform::Whatsapp, jid.clone());
        source.chat_type = if is_group { "group" } else { "dm" }.to_string();
        source.user_id = ev
            .get("sender")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or(Some(jid));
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

    pub async fn poll_bridge_events(&self) -> Result<Vec<MessageEvent>, String> {
        let resp = self
            .client
            .get(format!("{}/events", self.bridge_url))
            .send()
            .await
            .map_err(|e| format!("whatsapp bridge /events failed: {e}"))?;
        let val: Value = resp.json().await.map_err(|e| e.to_string())?;
        let arr = val
            .as_array()
            .or_else(|| val.get("events").and_then(Value::as_array));
        Ok(arr
            .map(|items| items.iter().filter_map(Self::parse_bridge_event).collect())
            .unwrap_or_default())
    }
}

#[async_trait]
impl PlatformAdapter for WhatsAppBaileysAdapter {
    fn platform(&self) -> Platform {
        Platform::Whatsapp
    }

    fn max_message_length(&self) -> usize {
        4096
    }

    fn is_polling_adapter(&self) -> bool {
        true
    }

    async fn poll_inbound(&self, _timeout_secs: u64) -> Result<Vec<MessageEvent>, String> {
        self.poll_bridge_events().await
    }

    async fn connect(&self) -> Result<(), String> {
        self.spawn_bridge()?;
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), String> {
        let child_opt = self.child.lock().take();
        if let Some(mut c) = child_opt {
            let _ = c.kill().await;
        }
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
                .post(format!("{}/send", self.bridge_url))
                .json(&json!({ "chatId": chat_id, "message": chunk }))
                .send()
                .await
                .map_err(|e| format!("whatsapp bridge /send failed: {e}"))?;
            if !resp.status().is_success() {
                let status = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                return Ok(SendResult::err(format!("HTTP {status}: {txt}")));
            }
            let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if let Some(id) = val
                .get("messageId")
                .or_else(|| val.get("id"))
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
