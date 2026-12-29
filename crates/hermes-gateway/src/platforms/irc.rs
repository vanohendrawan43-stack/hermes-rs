//! Native Rust TCP IRC adapter mirrored from `./reference/hermes-agent/plugins/platforms/irc/`.
//!
//! - Env vars: `IRC_SERVER`, `IRC_PORT`, `IRC_NICKNAME`, `IRC_CHANNEL`, `IRC_SERVER_PASSWORD`
//! - Full wire framing: `PASS`, `NICK`, `USER`, `JOIN`, `PING`/`PONG`, `PRIVMSG`, 512-byte line cap.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

use crate::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use crate::session::{Platform, SessionSource};

/// Safe payload length per IRC `PRIVMSG` line staying strictly under RFC 1459's 512-byte limit.
pub const IRC_MAX_LINE_BYTES: usize = 400;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedIrcLine {
    pub prefix: Option<String>,
    pub command: String,
    pub params: Vec<String>,
    pub trailing: Option<String>,
}

/// Parse a single RFC 1459 IRC wire line (`[:prefix] COMMAND [params...] [:trailing]`).
pub fn parse_irc_line(raw: &str) -> Option<ParsedIrcLine> {
    let line = raw.trim_end_matches(&['\r', '\n'][..]);
    if line.is_empty() {
        return None;
    }
    let mut rest = line;
    let prefix = if let Some(after) = rest.strip_prefix(':') {
        let (p, tail) = after.split_once(' ')?;
        rest = tail.trim_start();
        Some(p.to_string())
    } else {
        None
    };

    let (before_trailing, trailing) = match rest.split_once(" :") {
        Some((b, t)) => (b, Some(t.to_string())),
        None => (rest, None),
    };
    let mut parts = before_trailing.split_whitespace();
    let command = parts.next()?.to_ascii_uppercase();
    let params: Vec<String> = parts.map(str::to_string).collect();
    Some(ParsedIrcLine {
        prefix,
        command,
        params,
        trailing,
    })
}

/// Split an outbound message into IRC-safe lines strictly bounded by `IRC_MAX_LINE_BYTES`.
pub fn split_irc_lines(content: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for raw_line in content.lines() {
        if raw_line.len() <= IRC_MAX_LINE_BYTES {
            lines.push(raw_line.to_string());
        } else {
            let mut cur = String::new();
            for ch in raw_line.chars() {
                if cur.len() + ch.len_utf8() > IRC_MAX_LINE_BYTES {
                    lines.push(std::mem::take(&mut cur));
                }
                cur.push(ch);
            }
            if !cur.is_empty() {
                lines.push(cur);
            }
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

pub struct IrcAdapter {
    server: String,
    port: u16,
    nickname: String,
    channel: String,
    password: Option<String>,
    reader: Arc<AsyncMutex<Option<BufReader<OwnedReadHalf>>>>,
    writer: Arc<AsyncMutex<Option<OwnedWriteHalf>>>,
}

impl IrcAdapter {
    pub fn new(
        server: impl Into<String>,
        port: u16,
        nickname: impl Into<String>,
        channel: impl Into<String>,
        password: Option<String>,
    ) -> Self {
        Self {
            server: server.into(),
            port,
            nickname: nickname.into(),
            channel: channel.into(),
            password,
            reader: Arc::new(AsyncMutex::new(None)),
            writer: Arc::new(AsyncMutex::new(None)),
        }
    }

    pub fn from_env() -> Option<Self> {
        let server = std::env::var("IRC_SERVER").ok()?;
        let channel = std::env::var("IRC_CHANNEL").ok()?;
        if server.trim().is_empty() || channel.trim().is_empty() {
            return None;
        }
        let port = std::env::var("IRC_PORT")
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(6667);
        let nick = std::env::var("IRC_NICKNAME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "hermes".to_string());
        let pass = std::env::var("IRC_SERVER_PASSWORD")
            .ok()
            .filter(|s| !s.trim().is_empty());
        Some(Self::new(server.trim(), port, nick, channel.trim(), pass))
    }

    async fn write_raw(&self, line: &str) -> Result<(), String> {
        let mut guard = self.writer.lock().await;
        let w = guard
            .as_mut()
            .ok_or_else(|| "IRC socket not connected".to_string())?;
        w.write_all(format!("{line}\r\n").as_bytes())
            .await
            .map_err(|e| format!("IRC write failed: {e}"))?;
        w.flush()
            .await
            .map_err(|e| format!("IRC flush failed: {e}"))
    }

    /// Read lines from the connected IRC server, automatically answering `PING` with `PONG`,
    /// until `max_events` `PRIVMSG` events are collected.
    pub async fn receive_privmsgs(&self, max_events: usize) -> Result<Vec<MessageEvent>, String> {
        let mut events = Vec::new();
        while events.len() < max_events {
            let mut line = String::new();
            let n = {
                let mut guard = self.reader.lock().await;
                let r = guard
                    .as_mut()
                    .ok_or_else(|| "IRC socket not connected".to_string())?;
                r.read_line(&mut line)
                    .await
                    .map_err(|e| format!("IRC read failed: {e}"))?
            };
            if n == 0 {
                break;
            }
            let Some(parsed) = parse_irc_line(&line) else {
                continue;
            };
            match parsed.command.as_str() {
                "PING" => {
                    let token = parsed.trailing.as_deref().unwrap_or("");
                    self.write_raw(&format!("PONG :{token}")).await?;
                }
                "PRIVMSG" => {
                    let target = parsed.params.first().cloned().unwrap_or_default();
                    let text = parsed.trailing.unwrap_or_default();
                    let nick = parsed
                        .prefix
                        .as_deref()
                        .and_then(|p| p.split('!').next())
                        .unwrap_or("unknown")
                        .to_string();
                    let is_channel = target.starts_with('#') || target.starts_with('&');
                    let chat_id = if is_channel { target } else { nick.clone() };
                    let mid = format!("irc_{}", &Uuid::new_v4().simple().to_string()[..10]);
                    let mut source = SessionSource::new(Platform::Irc, chat_id);
                    source.chat_type = if is_channel { "channel" } else { "dm" }.to_string();
                    source.user_id = Some(nick.clone());
                    source.user_name = Some(nick);
                    source.message_id = Some(mid.clone());
                    events.push(MessageEvent {
                        message_id: mid,
                        text,
                        message_type: MessageType::Text,
                        source,
                        metadata: HashMap::new(),
                        attachments: Vec::new(),
                    });
                }
                _ => {}
            }
        }
        Ok(events)
    }
}

#[async_trait]
impl PlatformAdapter for IrcAdapter {
    fn platform(&self) -> Platform {
        Platform::Irc
    }

    fn max_message_length(&self) -> usize {
        IRC_MAX_LINE_BYTES
    }

    fn is_polling_adapter(&self) -> bool {
        true
    }

    async fn poll_inbound(&self, _timeout_secs: u64) -> Result<Vec<MessageEvent>, String> {
        self.receive_privmsgs(1).await
    }

    async fn connect(&self) -> Result<(), String> {
        let addr = format!("{}:{}", self.server, self.port);
        let stream = TcpStream::connect(&addr)
            .await
            .map_err(|e| format!("IRC connect '{addr}' failed: {e}"))?;
        let (r, w) = stream.into_split();
        *self.reader.lock().await = Some(BufReader::new(r));
        *self.writer.lock().await = Some(w);

        if let Some(ref pass) = self.password {
            self.write_raw(&format!("PASS {pass}")).await?;
        }
        self.write_raw(&format!("NICK {}", self.nickname)).await?;
        self.write_raw(&format!("USER {} 0 * :Hermes Agent", self.nickname))
            .await?;
        self.write_raw(&format!("JOIN {}", self.channel)).await?;
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), String> {
        let _ = self.write_raw("QUIT :Hermes shutting down").await;
        let _ = self.writer.lock().await.take();
        let _ = self.reader.lock().await.take();
        Ok(())
    }

    async fn send(
        &self,
        chat_id: &str,
        content: &str,
        _metadata: Option<&Value>,
    ) -> Result<SendResult, String> {
        for line in split_irc_lines(content) {
            self.write_raw(&format!("PRIVMSG {chat_id} :{line}"))
                .await?;
        }
        Ok(SendResult::ok(format!(
            "irc_{}",
            &Uuid::new_v4().simple().to_string()[..8]
        )))
    }
}
