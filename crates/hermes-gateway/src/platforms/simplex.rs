//! SimpleX Chat WebSocket CLI adapter mirrored from
//! `./reference/hermes-agent/plugins/platforms/simplex/`.
//!
//! - Env vars: `SIMPLEX_WS_URL` (default `ws://127.0.0.1:5225`)
//! - Wire protocol: `{"corrId": "<id>", "cmd": "..."}` correlated responses & `newChatItems` events.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use crate::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use crate::session::{Platform, SessionSource};

pub const DEFAULT_SIMPLEX_WS_URL: &str = "ws://127.0.0.1:5225";

type WsSink =
    futures::stream::SplitSink<WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>, WsMessage>;
type WsSource =
    futures::stream::SplitStream<WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>>;

pub struct SimplexAdapter {
    ws_url: String,
    corr_seq: AtomicU64,
    ws_tx: Arc<AsyncMutex<Option<WsSink>>>,
    ws_rx: Arc<AsyncMutex<Option<WsSource>>>,
}

impl SimplexAdapter {
    pub fn new(ws_url: impl Into<String>) -> Self {
        Self {
            ws_url: ws_url.into(),
            corr_seq: AtomicU64::new(1),
            ws_tx: Arc::new(AsyncMutex::new(None)),
            ws_rx: Arc::new(AsyncMutex::new(None)),
        }
    }

    pub fn from_env() -> Option<Self> {
        let url = std::env::var("SIMPLEX_WS_URL").ok()?;
        if url.trim().is_empty() {
            return None;
        }
        Some(Self::new(url.trim()))
    }

    pub fn parse_inbound_event(frame: &Value) -> Option<MessageEvent> {
        let resp = frame.get("resp")?;
        if resp.get("type").and_then(Value::as_str) != Some("newChatItems") {
            return None;
        }
        let item = resp
            .get("chatItems")
            .and_then(Value::as_array)
            .and_then(|a| a.first())?;
        let text = item
            .get("chatItem")
            .and_then(|ci| ci.get("content"))
            .and_then(|c| c.get("msgContent"))
            .and_then(|m| m.get("text"))
            .and_then(Value::as_str)
            .or_else(|| item.get("text").and_then(Value::as_str))?
            .to_string();
        let contact_id = item
            .get("chatInfo")
            .and_then(|ci| ci.get("contact"))
            .and_then(|c| c.get("contactId"))
            .map(|v| v.to_string())
            .or_else(|| item.get("contactId").map(|v| v.to_string()))?;
        let mid = item
            .get("chatItem")
            .and_then(|ci| ci.get("meta"))
            .and_then(|m| m.get("itemId"))
            .map(|v| v.to_string())
            .unwrap_or_else(|| "sx0".to_string());

        let mut source = SessionSource::new(Platform::Simplex, contact_id.clone());
        source.chat_type = "dm".to_string();
        source.user_id = Some(contact_id);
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

    /// Execute a correlated SimpleX CLI command over WebSocket, waiting for the matching `corrId`.
    pub async fn send_command(&self, cmd: &str) -> Result<Value, String> {
        let corr_id = format!("c{}", self.corr_seq.fetch_add(1, Ordering::SeqCst));
        let frame = json!({ "corrId": corr_id, "cmd": cmd });
        {
            let mut tx_guard = self.ws_tx.lock().await;
            let tx = tx_guard
                .as_mut()
                .ok_or_else(|| "SimpleX WS not connected".to_string())?;
            tx.send(WsMessage::Text(frame.to_string().into()))
                .await
                .map_err(|e| format!("SimpleX WS send failed: {e}"))?;
        }
        let mut rx_guard = self.ws_rx.lock().await;
        let rx = rx_guard
            .as_mut()
            .ok_or_else(|| "SimpleX WS not connected".to_string())?;
        while let Some(Ok(msg)) = rx.next().await {
            if let WsMessage::Text(txt) = msg
                && let Ok(val) = serde_json::from_str::<Value>(&txt)
                && val.get("corrId").and_then(Value::as_str) == Some(corr_id.as_str())
            {
                return Ok(val);
            }
        }
        Err("SimpleX WS closed before correlated response".to_string())
    }
}

#[async_trait]
impl PlatformAdapter for SimplexAdapter {
    fn platform(&self) -> Platform {
        Platform::Simplex
    }

    fn max_message_length(&self) -> usize {
        8000
    }

    fn is_polling_adapter(&self) -> bool {
        true
    }

    async fn poll_inbound(&self, _timeout_secs: u64) -> Result<Vec<MessageEvent>, String> {
        let mut rx_guard = self.ws_rx.lock().await;
        let rx = rx_guard
            .as_mut()
            .ok_or_else(|| "SimpleX WS not connected".to_string())?;
        while let Some(Ok(msg)) = rx.next().await {
            if let WsMessage::Text(txt) = msg
                && let Ok(val) = serde_json::from_str::<Value>(&txt)
                && let Some(ev) = Self::parse_inbound_event(&val)
            {
                return Ok(vec![ev]);
            }
        }
        Ok(Vec::new())
    }

    async fn connect(&self) -> Result<(), String> {
        let (ws, _) = connect_async(&self.ws_url)
            .await
            .map_err(|e| format!("SimpleX WS connect failed: {e}"))?;
        let (tx, rx) = ws.split();
        *self.ws_tx.lock().await = Some(tx);
        *self.ws_rx.lock().await = Some(rx);
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), String> {
        if let Some(mut tx) = self.ws_tx.lock().await.take() {
            let _ = tx.send(WsMessage::Close(None)).await;
        }
        let _ = self.ws_rx.lock().await.take();
        Ok(())
    }

    async fn send(
        &self,
        chat_id: &str,
        content: &str,
        _metadata: Option<&Value>,
    ) -> Result<SendResult, String> {
        let cmd = format!("@{chat_id} {content}");
        let resp = self.send_command(&cmd).await?;
        let corr_id = resp
            .get("corrId")
            .and_then(Value::as_str)
            .unwrap_or("sx_ok")
            .to_string();
        Ok(SendResult::ok(corr_id))
    }
}
