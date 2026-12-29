//! Core `PlatformAdapter` async trait, `MessageEvent`, `SendResult`,
//! TTL `MessageDeduplicator`, and `TwoStageMessageGuard` mirrored from
//! `./reference/hermes-agent/gateway/platforms/base.py`, `event.py`, and `helpers.py`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex as AsyncMutex;

use crate::chunking::{char_len, chunk_markdown_message, utf16_len};
use crate::session::{Platform, SessionSource};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageType {
    Text,
    Command,
    Image,
    Audio,
    Document,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    Image,
    Document,
    Audio,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboundAttachment {
    pub kind: AttachmentKind,
    pub local_path: String,
    pub mime_type: String,
    pub file_name: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base64_data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageEvent {
    pub message_id: String,
    pub text: String,
    pub message_type: MessageType,
    pub source: SessionSource,
    #[serde(default)]
    pub metadata: HashMap<String, Value>,
    #[serde(default)]
    pub attachments: Vec<InboundAttachment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendResult {
    pub success: bool,
    #[serde(default)]
    pub message_id: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

impl SendResult {
    pub fn ok(message_id: impl Into<String>) -> Self {
        Self {
            success: true,
            message_id: Some(message_id.into()),
            error: None,
        }
    }

    pub fn err(error: impl Into<String>) -> Self {
        Self {
            success: false,
            message_id: None,
            error: Some(error.into()),
        }
    }
}

/// Result returned by a webhook-driven `PlatformAdapter::handle_webhook`.
#[derive(Debug, Clone, Default)]
pub struct WebhookDispatchResult {
    pub http_status: u16,
    pub content_type: String,
    pub response_body: String,
    pub events: Vec<MessageEvent>,
}

/// Async trait implemented by all gateway platform adapters (API server, Webhook, MS Graph,
/// Relay, and Core/Extended messaging platforms in Fase 8C–8D).
#[async_trait]
pub trait PlatformAdapter: Send + Sync {
    fn platform(&self) -> Platform;
    fn max_message_length(&self) -> usize {
        4096
    }
    fn uses_utf16_length(&self) -> bool {
        self.platform() == Platform::Telegram
    }

    /// Returns `true` for polling / WebSocket / TCP adapters that `GatewayRunner` should
    /// continuously poll via `poll_inbound`.
    fn is_polling_adapter(&self) -> bool {
        false
    }

    async fn connect(&self) -> Result<(), String>;
    async fn disconnect(&self) -> Result<(), String>;
    async fn send(
        &self,
        chat_id: &str,
        content: &str,
        metadata: Option<&Value>,
    ) -> Result<SendResult, String>;

    async fn send_typing(&self, _chat_id: &str) -> Result<(), String> {
        Ok(())
    }

    /// Poll or read the next batch of inbound messages (used by `GatewayRunner` inbound loops).
    async fn poll_inbound(&self, _timeout_secs: u64) -> Result<Vec<MessageEvent>, String> {
        Ok(Vec::new())
    }

    /// Handle an inbound HTTP webhook request for webhook-driven adapters.
    fn handle_webhook(
        &self,
        _method: &str,
        _query: &str,
        _headers: &HashMap<String, String>,
        _body: &[u8],
    ) -> Result<WebhookDispatchResult, String> {
        Err(format!(
            "platform '{}' does not accept HTTP webhooks",
            self.platform().as_str()
        ))
    }

    /// Chunk `content` respecting this adapter's length limit and length unit (UTF-16 for Telegram).
    fn chunk_message(&self, content: &str) -> Vec<String> {
        let len_fn = if self.uses_utf16_length() {
            utf16_len
        } else {
            char_len
        };
        chunk_markdown_message(content, self.max_message_length(), len_fn)
    }
}

/// TTL + bounded-size inbound message deduplicator (`gateway/platforms/helpers.py`).
pub struct MessageDeduplicator {
    seen: Mutex<HashMap<String, Instant>>,
    max_size: usize,
    ttl: Duration,
}

impl MessageDeduplicator {
    pub fn new(max_size: usize, ttl: Duration) -> Self {
        Self {
            seen: Mutex::new(HashMap::new()),
            max_size: max_size.max(1),
            ttl,
        }
    }

    /// Returns `true` if `msg_id` was already seen within `ttl`; otherwise records it and returns `false`.
    pub fn is_duplicate(&self, msg_id: &str) -> bool {
        if msg_id.is_empty() {
            return false;
        }
        let now = Instant::now();
        let mut seen = self.seen.lock();
        if let Some(&ts) = seen.get(msg_id) {
            if now.duration_since(ts) < self.ttl {
                return true;
            }
            seen.remove(msg_id);
        }
        seen.insert(msg_id.to_string(), now);
        if seen.len() > self.max_size {
            let ttl = self.ttl;
            seen.retain(|_, ts| now.duration_since(*ts) < ttl);
            while seen.len() > self.max_size {
                if let Some(oldest_k) = seen
                    .iter()
                    .min_by_key(|(_, ts)| **ts)
                    .map(|(k, _)| k.clone())
                {
                    seen.remove(&oldest_k);
                } else {
                    break;
                }
            }
        }
        false
    }

    pub fn discard(&self, msg_id: &str) {
        self.seen.lock().remove(msg_id);
    }
}

/// Two-stage inbound message guard:
/// - Stage 1: Fast inbound deduplication (rejects replayed message IDs before queueing).
/// - Stage 2: Per-session async mutex ensuring only one turn executes at a time per session key.
pub struct TwoStageMessageGuard {
    dedup: MessageDeduplicator,
    session_locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}

impl TwoStageMessageGuard {
    pub fn new(max_dedup: usize, dedup_ttl: Duration) -> Self {
        Self {
            dedup: MessageDeduplicator::new(max_dedup, dedup_ttl),
            session_locks: Mutex::new(HashMap::new()),
        }
    }

    /// Stage 1: Returns `false` if duplicate, `true` if admitted.
    pub fn admit_message(&self, message_id: &str) -> bool {
        !self.dedup.is_duplicate(message_id)
    }

    /// Stage 2: Obtain the per-session serialization lock.
    pub fn session_lock(&self, session_key: &str) -> Arc<AsyncMutex<()>> {
        let mut map = self.session_locks.lock();
        Arc::clone(
            map.entry(session_key.to_string())
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    }
}
