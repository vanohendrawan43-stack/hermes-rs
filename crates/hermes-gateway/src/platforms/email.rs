//! Email (IMAP fetch/parse + SMTP send) adapter mirrored from
//! `./reference/hermes-agent/plugins/platforms/email/`.
//!
//! - Env vars: `EMAIL_ADDRESS`, `EMAIL_PASSWORD`, `EMAIL_IMAP_HOST`, `EMAIL_SMTP_HOST`
//!   (optional `EMAIL_IMAP_PORT`, `EMAIL_SMTP_PORT`)
//! - RFC 5322 parsing: `From`, `Subject`, `Message-ID`, `In-Reply-To`, `References`, plain/HTML extraction
//! - Injectable `EmailTransport` trait (real TCP SMTP/IMAP implementation + deterministic offline test transport)

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use uuid::Uuid;

use crate::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use crate::session::{Platform, SessionSource};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmailConfig {
    pub address: String,
    pub password: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub smtp_host: String,
    pub smtp_port: u16,
}

impl EmailConfig {
    pub fn from_env() -> Option<Self> {
        let address = std::env::var("EMAIL_ADDRESS").ok()?;
        let password = std::env::var("EMAIL_PASSWORD").ok()?;
        let imap_host = std::env::var("EMAIL_IMAP_HOST").ok()?;
        let smtp_host = std::env::var("EMAIL_SMTP_HOST").ok()?;
        if address.trim().is_empty()
            || password.trim().is_empty()
            || imap_host.trim().is_empty()
            || smtp_host.trim().is_empty()
        {
            return None;
        }
        let imap_port = std::env::var("EMAIL_IMAP_PORT")
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(993);
        let smtp_port = std::env::var("EMAIL_SMTP_PORT")
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(587);
        Some(Self {
            address: address.trim().to_string(),
            password,
            imap_host: imap_host.trim().to_string(),
            imap_port,
            smtp_host: smtp_host.trim().to_string(),
            smtp_port,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundEmail {
    pub from: String,
    pub to: String,
    pub subject: String,
    pub body: String,
    pub message_id: String,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
}

/// Pluggable IMAP/SMTP transport abstraction (real TCP or deterministic in-memory test transport).
#[async_trait]
pub trait EmailTransport: Send + Sync {
    async fn fetch_unseen_rfc822(&self) -> Result<Vec<String>, String>;
    async fn send_email(&self, mail: &OutboundEmail) -> Result<String, String>;
}

/// Direct TCP SMTP/IMAP transport for local/plaintext/STARTTLS mail servers.
pub struct TcpEmailTransport {
    pub config: EmailConfig,
}

#[async_trait]
impl EmailTransport for TcpEmailTransport {
    async fn fetch_unseen_rfc822(&self) -> Result<Vec<String>, String> {
        let addr = format!("{}:{}", self.config.imap_host, self.config.imap_port);
        let stream = TcpStream::connect(&addr)
            .await
            .map_err(|e| format!("IMAP connect '{addr}' failed: {e}"))?;
        let (r, mut w) = stream.into_split();
        let mut reader = BufReader::new(r);
        let mut line = String::new();
        let _ = reader.read_line(&mut line).await;
        let cmd = format!(
            "A1 LOGIN \"{}\" \"{}\"\r\nA2 SELECT INBOX\r\nA3 SEARCH UNSEEN\r\n",
            self.config.address, self.config.password
        );
        w.write_all(cmd.as_bytes())
            .await
            .map_err(|e| format!("IMAP write failed: {e}"))?;
        let _ = w.flush().await;

        let mut unseen_ids: Vec<String> = Vec::new();
        for _ in 0..64 {
            line.clear();
            let n = reader
                .read_line(&mut line)
                .await
                .map_err(|e| format!("IMAP read failed: {e}"))?;
            if n == 0 {
                break;
            }
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("* SEARCH") {
                for tok in rest.split_whitespace() {
                    if tok.chars().all(|c| c.is_ascii_digit()) {
                        unseen_ids.push(tok.to_string());
                    }
                }
            }
            if trimmed.starts_with("A3 ") {
                break;
            }
        }

        let mut messages = Vec::new();
        for (idx, id) in unseen_ids.iter().take(16).enumerate() {
            let tag = format!("F{idx}");
            let fetch_cmd = format!("{tag} FETCH {id} (RFC822)\r\n");
            w.write_all(fetch_cmd.as_bytes())
                .await
                .map_err(|e| format!("IMAP FETCH write failed: {e}"))?;
            let _ = w.flush().await;

            let mut raw_msg = String::new();
            for _ in 0..1024 {
                line.clear();
                let n = reader.read_line(&mut line).await.unwrap_or(0);
                if n == 0 || line.trim().starts_with(&format!("{tag} ")) {
                    break;
                }
                if !line.starts_with("* ") && line.trim() != ")" {
                    raw_msg.push_str(&line);
                }
            }
            if !raw_msg.trim().is_empty() {
                messages.push(raw_msg);
            }
        }

        let _ = w.write_all(b"A9 LOGOUT\r\n").await;
        let _ = w.flush().await;
        Ok(messages)
    }

    async fn send_email(&self, mail: &OutboundEmail) -> Result<String, String> {
        let addr = format!("{}:{}", self.config.smtp_host, self.config.smtp_port);
        let stream = TcpStream::connect(&addr)
            .await
            .map_err(|e| format!("SMTP connect '{addr}' failed: {e}"))?;
        let (r, mut w) = stream.into_split();
        let mut reader = BufReader::new(r);
        let mut line = String::new();
        let _ = reader.read_line(&mut line).await;

        let mut raw = format!(
            "EHLO hermes-rs\r\nMAIL FROM:<{}>\r\nRCPT TO:<{}>\r\nDATA\r\nFrom: {}\r\nTo: {}\r\nSubject: {}\r\nMessage-ID: {}\r\n",
            mail.from, mail.to, mail.from, mail.to, mail.subject, mail.message_id
        );
        if let Some(ref irt) = mail.in_reply_to {
            raw.push_str(&format!("In-Reply-To: {irt}\r\n"));
        }
        if let Some(ref refs) = mail.references {
            raw.push_str(&format!("References: {refs}\r\n"));
        }
        raw.push_str(&format!("\r\n{}\r\n.\r\nQUIT\r\n", mail.body));
        w.write_all(raw.as_bytes())
            .await
            .map_err(|e| format!("SMTP write failed: {e}"))?;
        let _ = w.flush().await;
        Ok(mail.message_id.clone())
    }
}

/// Extract bare email address from `"Display Name <alice@example.com>"` or `"alice@example.com"`.
pub fn extract_email_address(raw: &str) -> String {
    if let (Some(lt), Some(gt)) = (raw.find('<'), raw.rfind('>'))
        && lt < gt
    {
        return raw[lt + 1..gt].trim().to_ascii_lowercase();
    }
    raw.trim().to_ascii_lowercase()
}

/// Strip basic HTML tags into readable plain text.
pub fn strip_html_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parse a raw RFC 5322 email message into a `MessageEvent` preserving `In-Reply-To` / `References`.
pub fn parse_rfc822_message(raw: &str) -> Option<MessageEvent> {
    let normalized = raw.replace("\r\n", "\n");
    let (head, body) = normalized
        .split_once("\n\n")
        .unwrap_or((normalized.as_str(), ""));
    let mut headers: HashMap<String, String> = HashMap::new();
    for line in head.lines() {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let from = extract_email_address(headers.get("from")?);
    let subject = headers.get("subject").cloned().unwrap_or_default();
    let msg_id = headers
        .get("message-id")
        .cloned()
        .unwrap_or_else(|| format!("<{}@hermes.local>", Uuid::new_v4().simple()));
    let content_type = headers
        .get("content-type")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let text = if content_type.contains("text/html") {
        strip_html_tags(body)
    } else {
        body.trim().to_string()
    };

    let mut source = SessionSource::new(Platform::Email, from.clone());
    source.chat_type = "dm".to_string();
    source.user_id = Some(from);
    source.message_id = Some(msg_id.clone());
    source.thread_id = headers
        .get("in-reply-to")
        .or_else(|| headers.get("references"))
        .cloned();

    let mut metadata = HashMap::new();
    metadata.insert("subject".to_string(), Value::String(subject));
    if let Some(irt) = headers.get("in-reply-to") {
        metadata.insert("in_reply_to".to_string(), Value::String(irt.clone()));
    }
    if let Some(refs) = headers.get("references") {
        metadata.insert("references".to_string(), Value::String(refs.clone()));
    }

    Some(MessageEvent {
        message_id: msg_id,
        text,
        message_type: MessageType::Text,
        source,
        metadata,
        attachments: Vec::new(),
    })
}

pub struct EmailAdapter {
    config: EmailConfig,
    transport: Arc<dyn EmailTransport>,
}

impl EmailAdapter {
    pub fn new(config: EmailConfig, transport: Arc<dyn EmailTransport>) -> Self {
        Self { config, transport }
    }

    pub fn from_env() -> Option<Self> {
        let cfg = EmailConfig::from_env()?;
        let transport = Arc::new(TcpEmailTransport {
            config: cfg.clone(),
        });
        Some(Self::new(cfg, transport))
    }

    pub async fn poll_inbox(&self) -> Result<Vec<MessageEvent>, String> {
        let raw_msgs = self.transport.fetch_unseen_rfc822().await?;
        Ok(raw_msgs
            .iter()
            .filter_map(|r| parse_rfc822_message(r))
            .collect())
    }
}

#[async_trait]
impl PlatformAdapter for EmailAdapter {
    fn platform(&self) -> Platform {
        Platform::Email
    }

    fn max_message_length(&self) -> usize {
        65_536
    }

    fn is_polling_adapter(&self) -> bool {
        true
    }

    async fn poll_inbound(&self, _timeout_secs: u64) -> Result<Vec<MessageEvent>, String> {
        self.poll_inbox().await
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
        let subject = metadata
            .and_then(|m| m.get("subject").and_then(Value::as_str))
            .map(|s| {
                if s.to_ascii_lowercase().starts_with("re:") {
                    s.to_string()
                } else {
                    format!("Re: {s}")
                }
            })
            .unwrap_or_else(|| "Hermes Agent Reply".to_string());
        let in_reply_to = metadata
            .and_then(|m| {
                m.get("in_reply_to")
                    .or_else(|| m.get("message_id"))
                    .and_then(Value::as_str)
            })
            .map(str::to_string);
        let references = metadata
            .and_then(|m| m.get("references").and_then(Value::as_str))
            .map(str::to_string)
            .or_else(|| in_reply_to.clone());

        let mail = OutboundEmail {
            from: self.config.address.clone(),
            to: extract_email_address(chat_id),
            subject,
            body: content.to_string(),
            message_id: format!("<{}@hermes.local>", Uuid::new_v4().simple()),
            in_reply_to,
            references,
        };
        let mid = self.transport.send_email(&mail).await?;
        Ok(SendResult::ok(mid))
    }
}
