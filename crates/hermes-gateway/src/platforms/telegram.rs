//! Telegram Bot API adapter mirrored from `./reference/hermes-agent/plugins/platforms/telegram/`.
//!
//! - Env var: `TELEGRAM_BOT_TOKEN` (optional override `TELEGRAM_API_BASE`)
//! - Long-poll `getUpdates` + `parse_update` (DM, group, forum `message_thread_id`)
//! - Outbound `sendMessage` with UTF-16 4096-unit chunking, `message_thread_id`,
//!   Markdown/HTML `parse_mode` with automatic plain-text fallback on HTTP 400
//! - `sendChatAction` (`typing`)

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use crate::platforms::build_http_client;
use crate::session::{Platform, SessionSource};

pub const DEFAULT_TELEGRAM_API_BASE: &str = "https://api.telegram.org";

pub struct TelegramAdapter {
    token: String,
    api_base: String,
    client: reqwest::Client,
    last_update_id: AtomicI64,
}

impl TelegramAdapter {
    pub fn new(token: impl Into<String>, api_base: Option<String>) -> Self {
        let base = api_base
            .unwrap_or_else(|| DEFAULT_TELEGRAM_API_BASE.to_string())
            .trim_end_matches('/')
            .to_string();
        let client = build_http_client(&base);
        Self {
            token: token.into(),
            api_base: base,
            client,
            last_update_id: AtomicI64::new(0),
        }
    }

    pub fn from_env() -> Option<Self> {
        let token = std::env::var("TELEGRAM_BOT_TOKEN").ok()?;
        if token.trim().is_empty() {
            return None;
        }
        let base = std::env::var("TELEGRAM_API_BASE")
            .ok()
            .filter(|s| !s.trim().is_empty());
        Some(Self::new(token.trim(), base))
    }

    fn endpoint(&self, method: &str) -> String {
        format!("{}/bot{}/{method}", self.api_base, self.token)
    }

    /// Long-poll `getUpdates` and convert new messages into `MessageEvent`s.
    pub async fn poll_updates(&self, timeout_secs: u64) -> Result<Vec<MessageEvent>, String> {
        let offset = self.last_update_id.load(Ordering::SeqCst);
        let mut body = json!({ "timeout": timeout_secs });
        if offset > 0 {
            body["offset"] = json!(offset + 1);
        }
        let resp = self
            .client
            .post(self.endpoint("getUpdates"))
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                hermes_types::redaction::sanitize_error_text(&format!(
                    "telegram getUpdates failed: {e}"
                ))
            })?;
        let val: Value = resp
            .json()
            .await
            .map_err(|e| format!("telegram getUpdates JSON parse failed: {e}"))?;
        let Some(updates) = val.get("result").and_then(Value::as_array) else {
            return Ok(Vec::new());
        };
        let mut events = Vec::new();
        for upd in updates {
            if let Some(uid) = upd.get("update_id").and_then(Value::as_i64) {
                self.last_update_id.fetch_max(uid, Ordering::SeqCst);
            }
            if let Some(ev) = Self::parse_update(upd) {
                events.push(ev);
            }
        }
        Ok(events)
    }

    /// Parse a single Telegram `Update` JSON object into a `MessageEvent`.
    pub fn parse_update(update: &Value) -> Option<MessageEvent> {
        let msg = update
            .get("message")
            .or_else(|| update.get("edited_message"))?;
        let text = msg
            .get("text")
            .or_else(|| msg.get("caption"))
            .and_then(Value::as_str)?
            .to_string();
        let chat = msg.get("chat")?;
        let chat_id = chat.get("id")?.to_string();
        let chat_type = match chat
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("private")
        {
            "private" => "dm",
            "channel" => "channel",
            _ => "group",
        };
        let mut source = SessionSource::new(Platform::Telegram, chat_id);
        source.chat_type = chat_type.to_string();
        source.chat_name = chat
            .get("title")
            .or_else(|| chat.get("username"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(from) = msg.get("from") {
            source.user_id = from.get("id").map(|v| v.to_string());
            source.user_name = from
                .get("username")
                .or_else(|| from.get("first_name"))
                .and_then(Value::as_str)
                .map(str::to_string);
            source.is_bot = from.get("is_bot").and_then(Value::as_bool).unwrap_or(false);
        }
        if let Some(tid) = msg.get("message_thread_id") {
            source.thread_id = Some(tid.to_string());
        }
        let message_id = msg
            .get("message_id")
            .map(|v| v.to_string())
            .unwrap_or_else(|| "0".to_string());
        source.message_id = Some(message_id.clone());

        let message_type = if text.starts_with('/') {
            MessageType::Command
        } else {
            MessageType::Text
        };
        Some(MessageEvent {
            message_id,
            text,
            message_type,
            source,
            metadata: HashMap::new(),
        })
    }

    async fn send_single_chunk(
        &self,
        chat_id: &str,
        chunk: &str,
        thread_id: Option<&str>,
        parse_mode: Option<&str>,
    ) -> Result<(u16, Value), String> {
        let mut payload = json!({
            "chat_id": chat_id,
            "text": chunk,
        });
        if let Some(tid) = thread_id
            && let Ok(n) = tid.parse::<i64>()
        {
            payload["message_thread_id"] = json!(n);
        }
        if let Some(pm) = parse_mode {
            payload["parse_mode"] = json!(pm);
        }
        let resp = self
            .client
            .post(self.endpoint("sendMessage"))
            .json(&payload)
            .send()
            .await
            .map_err(|e| {
                hermes_types::redaction::sanitize_error_text(&format!(
                    "telegram sendMessage failed: {e}"
                ))
            })?;
        let status = resp.status().as_u16();
        let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
        Ok((status, val))
    }
}

#[async_trait]
impl PlatformAdapter for TelegramAdapter {
    fn platform(&self) -> Platform {
        Platform::Telegram
    }

    fn max_message_length(&self) -> usize {
        4096
    }

    fn uses_utf16_length(&self) -> bool {
        true
    }

    fn is_polling_adapter(&self) -> bool {
        true
    }

    async fn poll_inbound(&self, timeout_secs: u64) -> Result<Vec<MessageEvent>, String> {
        self.poll_updates(timeout_secs).await
    }

    async fn connect(&self) -> Result<(), String> {
        let resp = self
            .client
            .get(self.endpoint("getMe"))
            .send()
            .await
            .map_err(|e| {
                hermes_types::redaction::sanitize_error_text(&format!("telegram getMe failed: {e}"))
            })?;
        if !resp.status().is_success() {
            return Err(format!("telegram getMe returned HTTP {}", resp.status()));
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
        let thread_id = metadata.and_then(|m| {
            m.get("message_thread_id")
                .or_else(|| m.get("thread_id"))
                .and_then(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .or_else(|| Some(v.to_string()))
                })
        });
        let parse_mode = metadata
            .and_then(|m| m.get("parse_mode").and_then(Value::as_str))
            .unwrap_or("HTML");

        let safe_content = if content.trim().is_empty() {
            "(no response text)"
        } else {
            content
        };
        let chunks = self.chunk_message(safe_content);
        let mut last_msg_id = None;

        for chunk in chunks {
            let (status, val) = self
                .send_single_chunk(chat_id, &chunk, thread_id.as_deref(), Some(parse_mode))
                .await?;
            let final_val =
                if status == 400 || val.get("ok").and_then(Value::as_bool) == Some(false) {
                    // Automatic plain-text fallback when HTML/Markdown entity parsing fails.
                    let (_, fallback_val) = self
                        .send_single_chunk(chat_id, &chunk, thread_id.as_deref(), None)
                        .await?;
                    fallback_val
                } else {
                    val
                };
            if final_val.get("ok").and_then(Value::as_bool) == Some(false) {
                let err = final_val
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("telegram sendMessage rejected");
                return Ok(SendResult::err(err));
            }
            if let Some(mid) = final_val
                .get("result")
                .and_then(|r| r.get("message_id"))
                .map(|v| v.to_string())
            {
                last_msg_id = Some(mid);
            }
        }

        Ok(SendResult {
            success: true,
            message_id: last_msg_id,
            error: None,
        })
    }

    async fn send_typing(&self, chat_id: &str) -> Result<(), String> {
        let _ = self
            .client
            .post(self.endpoint("sendChatAction"))
            .json(&json!({ "chat_id": chat_id, "action": "typing" }))
            .send()
            .await
            .map_err(|e| {
                hermes_types::redaction::sanitize_error_text(&format!(
                    "telegram sendChatAction failed: {e}"
                ))
            })?;
        Ok(())
    }
}
