//! Discord Gateway WebSocket v10 + REST v10 adapter mirrored from
//! `./reference/hermes-agent/plugins/platforms/discord/`.
//!
//! - Env var: `DISCORD_BOT_TOKEN` (optional `DISCORD_API_BASE`, `DISCORD_GATEWAY_URL`)
//! - Gateway WS v10: op 10 `HELLO` (`heartbeat_interval`), op 2 `IDENTIFY`, op 6 `RESUME`,
//!   op 1 `HEARTBEAT`, op 0 `MESSAGE_CREATE` → `MessageEvent`
//! - REST v10 `sendMessage` (2000-char Markdown chunking) + `triggerTyping`

use std::collections::HashMap;

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use crate::platforms::build_http_client;
use crate::session::{Platform, SessionSource};

pub const DEFAULT_DISCORD_API_BASE: &str = "https://discord.com/api/v10";
pub const DEFAULT_DISCORD_GATEWAY_URL: &str = "wss://gateway.discord.gg/?v=10&encoding=json";
/// GUILDS (1) | GUILD_MESSAGES (512) | DIRECT_MESSAGES (4096) | MESSAGE_CONTENT (32768)
pub const DEFAULT_DISCORD_INTENTS: u64 = 1 | 512 | 4096 | 32768;

#[derive(Debug, Clone, Default)]
pub struct DiscordSessionResume {
    pub session_id: Option<String>,
    pub sequence: Option<u64>,
}

pub struct DiscordAdapter {
    token: String,
    api_base: String,
    gateway_url: String,
    client: reqwest::Client,
    resume: Mutex<DiscordSessionResume>,
}

impl DiscordAdapter {
    pub fn new(
        token: impl Into<String>,
        api_base: Option<String>,
        gateway_url: Option<String>,
    ) -> Self {
        let base = api_base
            .unwrap_or_else(|| DEFAULT_DISCORD_API_BASE.to_string())
            .trim_end_matches('/')
            .to_string();
        let gw = gateway_url.unwrap_or_else(|| DEFAULT_DISCORD_GATEWAY_URL.to_string());
        let client = build_http_client(&base);
        Self {
            token: token.into(),
            api_base: base,
            gateway_url: gw,
            client,
            resume: Mutex::new(DiscordSessionResume::default()),
        }
    }

    pub fn from_env() -> Option<Self> {
        let token = std::env::var("DISCORD_BOT_TOKEN").ok()?;
        if token.trim().is_empty() {
            return None;
        }
        let base = std::env::var("DISCORD_API_BASE")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let gw = std::env::var("DISCORD_GATEWAY_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());
        Some(Self::new(token.trim(), base, gw))
    }

    /// Connect to Discord Gateway WebSocket v10, perform HELLO -> IDENTIFY/RESUME + initial
    /// HEARTBEAT, and read up to `max_events` `MESSAGE_CREATE` dispatch events.
    pub async fn receive_gateway_events(
        &self,
        max_events: usize,
    ) -> Result<Vec<MessageEvent>, String> {
        let (mut ws, _) = connect_async(&self.gateway_url)
            .await
            .map_err(|e| format!("discord gateway ws connect failed: {e}"))?;

        let mut events = Vec::new();
        while let Some(Ok(msg)) = ws.next().await {
            let WsMessage::Text(txt) = msg else { continue };
            let Ok(frame) = serde_json::from_str::<Value>(&txt) else {
                continue;
            };
            let op = frame.get("op").and_then(Value::as_u64).unwrap_or(99);
            if let Some(seq) = frame.get("s").and_then(Value::as_u64) {
                self.resume.lock().sequence = Some(seq);
            }
            match op {
                10 => {
                    // HELLO -> send IDENTIFY or RESUME + immediate heartbeat
                    let resume_state = self.resume.lock().clone();
                    let auth_frame = if let (Some(sid), Some(seq)) =
                        (resume_state.session_id, resume_state.sequence)
                    {
                        json!({
                            "op": 6,
                            "d": { "token": self.token, "session_id": sid, "seq": seq }
                        })
                    } else {
                        json!({
                            "op": 2,
                            "d": {
                                "token": self.token,
                                "intents": DEFAULT_DISCORD_INTENTS,
                                "properties": {
                                    "os": std::env::consts::OS,
                                    "browser": "hermes-rs",
                                    "device": "hermes-rs"
                                }
                            }
                        })
                    };
                    ws.send(WsMessage::Text(auth_frame.to_string().into()))
                        .await
                        .map_err(|e| format!("discord identify send failed: {e}"))?;
                    let hb = json!({ "op": 1, "d": self.resume.lock().sequence });
                    let _ = ws.send(WsMessage::Text(hb.to_string().into())).await;
                }
                0 => {
                    let event_name = frame.get("t").and_then(Value::as_str).unwrap_or("");
                    if event_name == "READY"
                        && let Some(sid) = frame
                            .get("d")
                            .and_then(|d| d.get("session_id"))
                            .and_then(Value::as_str)
                    {
                        self.resume.lock().session_id = Some(sid.to_string());
                    } else if event_name == "MESSAGE_CREATE"
                        && let Some(d) = frame.get("d")
                        && let Some(ev) = Self::parse_message_create(d)
                    {
                        events.push(ev);
                        if events.len() >= max_events {
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
        let _ = ws.send(WsMessage::Close(None)).await;
        Ok(events)
    }

    pub fn parse_message_create(d: &Value) -> Option<MessageEvent> {
        let content = d.get("content").and_then(Value::as_str)?.to_string();
        let channel_id = d.get("channel_id").and_then(Value::as_str)?.to_string();
        let message_id = d
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("0")
            .to_string();
        let guild_id = d
            .get("guild_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        let mut source = SessionSource::new(Platform::Discord, channel_id);
        source.chat_type = if guild_id.is_some() {
            "channel".to_string()
        } else {
            "dm".to_string()
        };
        source.scope_id = guild_id.clone();
        source.guild_id = guild_id;
        source.message_id = Some(message_id.clone());
        if let Some(author) = d.get("author") {
            source.user_id = author.get("id").and_then(Value::as_str).map(str::to_string);
            source.user_name = author
                .get("username")
                .and_then(Value::as_str)
                .map(str::to_string);
            source.is_bot = author.get("bot").and_then(Value::as_bool).unwrap_or(false);
        }
        if let Some(thread) = d.get("thread") {
            source.thread_id = thread.get("id").and_then(Value::as_str).map(str::to_string);
        }
        Some(MessageEvent {
            message_id,
            text: content,
            message_type: MessageType::Text,
            source,
            metadata: HashMap::new(),
            attachments: Vec::new(),
        })
    }
}

#[async_trait]
impl PlatformAdapter for DiscordAdapter {
    fn platform(&self) -> Platform {
        Platform::Discord
    }

    fn max_message_length(&self) -> usize {
        2000
    }

    fn is_polling_adapter(&self) -> bool {
        true
    }

    async fn poll_inbound(&self, _timeout_secs: u64) -> Result<Vec<MessageEvent>, String> {
        self.receive_gateway_events(1).await
    }

    async fn connect(&self) -> Result<(), String> {
        let resp = self
            .client
            .get(format!("{}/users/@me", self.api_base))
            .header("Authorization", format!("Bot {}", self.token))
            .send()
            .await
            .map_err(|e| format!("discord connect failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "discord /users/@me returned HTTP {}",
                resp.status()
            ));
        }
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
        let target_channel = metadata
            .and_then(|m| m.get("thread_id").and_then(Value::as_str))
            .unwrap_or(chat_id);
        let chunks = self.chunk_message(content);
        let mut last_id = None;
        for chunk in chunks {
            let resp = self
                .client
                .post(format!(
                    "{}/channels/{target_channel}/messages",
                    self.api_base
                ))
                .header("Authorization", format!("Bot {}", self.token))
                .json(&json!({ "content": chunk }))
                .send()
                .await
                .map_err(|e| format!("discord sendMessage failed: {e}"))?;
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

    async fn send_typing(&self, chat_id: &str) -> Result<(), String> {
        let _ = self
            .client
            .post(format!("{}/channels/{chat_id}/typing", self.api_base))
            .header("Authorization", format!("Bot {}", self.token))
            .send()
            .await
            .map_err(|e| format!("discord typing failed: {e}"))?;
        Ok(())
    }
}
