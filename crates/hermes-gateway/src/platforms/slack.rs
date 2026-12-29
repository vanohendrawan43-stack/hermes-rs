//! Slack Socket Mode WebSocket + Web API adapter mirrored from
//! `./reference/hermes-agent/plugins/platforms/slack/`.
//!
//! - Env vars: `SLACK_BOT_TOKEN`, `SLACK_APP_TOKEN` (optional `SLACK_API_BASE`)
//! - Socket Mode: `POST /apps.connections.open` + WebSocket envelope `ack` + `events_api` parsing
//! - Web API: `chat.postMessage` (`thread_ts`, `mrkdwn: true`), `reactions.add`

use std::collections::HashMap;

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use crate::platforms::build_http_client;
use crate::session::{Platform, SessionSource};

pub const DEFAULT_SLACK_API_BASE: &str = "https://slack.com/api";

pub struct SlackAdapter {
    bot_token: String,
    app_token: Option<String>,
    api_base: String,
    client: reqwest::Client,
}

impl SlackAdapter {
    pub fn new(
        bot_token: impl Into<String>,
        app_token: Option<String>,
        api_base: Option<String>,
    ) -> Self {
        let base = api_base
            .unwrap_or_else(|| DEFAULT_SLACK_API_BASE.to_string())
            .trim_end_matches('/')
            .to_string();
        let client = build_http_client(&base);
        Self {
            bot_token: bot_token.into(),
            app_token,
            api_base: base,
            client,
        }
    }

    pub fn from_env() -> Option<Self> {
        let bot = std::env::var("SLACK_BOT_TOKEN").ok()?;
        if bot.trim().is_empty() {
            return None;
        }
        let app = std::env::var("SLACK_APP_TOKEN")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let base = std::env::var("SLACK_API_BASE")
            .ok()
            .filter(|s| !s.trim().is_empty());
        Some(Self::new(bot.trim(), app, base))
    }

    /// Call `apps.connections.open` using `SLACK_APP_TOKEN` to retrieve the Socket Mode WSS URL.
    pub async fn open_socket_mode_url(&self) -> Result<String, String> {
        let app_tok = self
            .app_token
            .as_deref()
            .ok_or_else(|| "SLACK_APP_TOKEN is required for Socket Mode".to_string())?;
        let resp = self
            .client
            .post(format!("{}/apps.connections.open", self.api_base))
            .bearer_auth(app_tok)
            .send()
            .await
            .map_err(|e| format!("slack apps.connections.open failed: {e}"))?;
        let val: Value = resp.json().await.map_err(|e| e.to_string())?;
        if val.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(format!("slack apps.connections.open error: {val}"));
        }
        val.get("url")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| "slack apps.connections.open missing url".to_string())
    }

    /// Connect to Socket Mode WS URL, ACK each envelope, and collect up to `max_events` messages.
    pub async fn receive_socket_mode_events(
        &self,
        max_events: usize,
    ) -> Result<Vec<MessageEvent>, String> {
        let ws_url = self.open_socket_mode_url().await?;
        let (mut ws, _) = connect_async(&ws_url)
            .await
            .map_err(|e| format!("slack socket mode ws connect failed: {e}"))?;

        let mut events = Vec::new();
        while let Some(Ok(msg)) = ws.next().await {
            let WsMessage::Text(txt) = msg else { continue };
            let Ok(env) = serde_json::from_str::<Value>(&txt) else {
                continue;
            };
            if let Some(eid) = env.get("envelope_id").and_then(Value::as_str) {
                let ack = json!({ "envelope_id": eid });
                ws.send(WsMessage::Text(ack.to_string().into()))
                    .await
                    .map_err(|e| format!("slack envelope ack failed: {e}"))?;
            }
            if let Some(ev) = Self::parse_socket_envelope(&env) {
                events.push(ev);
                if events.len() >= max_events {
                    break;
                }
            }
        }
        let _ = ws.send(WsMessage::Close(None)).await;
        Ok(events)
    }

    pub fn parse_socket_envelope(env: &Value) -> Option<MessageEvent> {
        let payload = env.get("payload")?;
        let team_id = payload
            .get("team_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        let event = payload.get("event")?;
        if event.get("type").and_then(Value::as_str) != Some("message")
            && event.get("type").and_then(Value::as_str) != Some("app_mention")
        {
            return None;
        }
        let text = event.get("text").and_then(Value::as_str)?.to_string();
        let channel = event.get("channel").and_then(Value::as_str)?.to_string();
        let ts = event
            .get("ts")
            .and_then(Value::as_str)
            .unwrap_or("0")
            .to_string();
        let mut source = SessionSource::new(Platform::Slack, channel);
        source.chat_type = match event.get("channel_type").and_then(Value::as_str) {
            Some("im") => "dm".to_string(),
            _ => "group".to_string(),
        };
        source.scope_id = team_id;
        source.user_id = event
            .get("user")
            .and_then(Value::as_str)
            .map(str::to_string);
        source.thread_id = event
            .get("thread_ts")
            .and_then(Value::as_str)
            .map(str::to_string);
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

    pub async fn add_reaction(
        &self,
        channel: &str,
        timestamp: &str,
        emoji_name: &str,
    ) -> Result<(), String> {
        let resp = self
            .client
            .post(format!("{}/reactions.add", self.api_base))
            .bearer_auth(&self.bot_token)
            .json(&json!({
                "channel": channel,
                "timestamp": timestamp,
                "name": emoji_name,
            }))
            .send()
            .await
            .map_err(|e| format!("slack reactions.add failed: {e}"))?;
        let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
        if val.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(format!("slack reactions.add error: {val}"));
        }
        Ok(())
    }
}

#[async_trait]
impl PlatformAdapter for SlackAdapter {
    fn platform(&self) -> Platform {
        Platform::Slack
    }

    fn max_message_length(&self) -> usize {
        4000
    }

    fn is_polling_adapter(&self) -> bool {
        self.app_token.is_some()
    }

    async fn poll_inbound(&self, _timeout_secs: u64) -> Result<Vec<MessageEvent>, String> {
        self.receive_socket_mode_events(1).await
    }

    async fn connect(&self) -> Result<(), String> {
        let resp = self
            .client
            .post(format!("{}/auth.test", self.api_base))
            .bearer_auth(&self.bot_token)
            .send()
            .await
            .map_err(|e| format!("slack auth.test failed: {e}"))?;
        let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
        if val.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(format!("slack auth.test rejected: {val}"));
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
        let thread_ts = metadata.and_then(|m| {
            m.get("thread_ts")
                .or_else(|| m.get("thread_id"))
                .and_then(Value::as_str)
        });
        let chunks = self.chunk_message(content);
        let mut last_ts = None;

        for chunk in chunks {
            let mut body = json!({
                "channel": chat_id,
                "text": chunk,
                "mrkdwn": true,
            });
            if let Some(ts) = thread_ts {
                body["thread_ts"] = json!(ts);
            }
            let resp = self
                .client
                .post(format!("{}/chat.postMessage", self.api_base))
                .bearer_auth(&self.bot_token)
                .json(&body)
                .send()
                .await
                .map_err(|e| format!("slack chat.postMessage failed: {e}"))?;
            let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if val.get("ok").and_then(Value::as_bool) != Some(true) {
                let err = val
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("slack chat.postMessage failed");
                return Ok(SendResult::err(err));
            }
            if let Some(ts) = val.get("ts").and_then(Value::as_str) {
                last_ts = Some(ts.to_string());
            }
        }
        Ok(SendResult {
            success: true,
            message_id: last_ts,
            error: None,
        })
    }
}
