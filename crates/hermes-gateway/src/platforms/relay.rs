//! WebSocket `RelayAdapter` mirrored from `./reference/hermes-agent/gateway/relay/adapter.py`
//! and `descriptor.py`.

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use crate::adapter::{PlatformAdapter, SendResult};
use crate::session::Platform;

/// Handshake capability descriptor advertised by an upstream relay connector.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityDescriptor {
    pub fronted_platforms: Vec<Platform>,
    #[serde(default = "default_max_len")]
    pub max_message_length: usize,
    #[serde(default)]
    pub length_unit: String, // "chars" | "utf16"
}

fn default_max_len() -> usize {
    4096
}

type WsSink =
    futures::stream::SplitSink<WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>, WsMessage>;
type WsSource =
    futures::stream::SplitStream<WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>>;

/// Generic WebSocket-backed gateway relay adapter.
pub struct RelayAdapter {
    relay_url: String,
    bearer_token: Option<String>,
    descriptor: Mutex<Option<CapabilityDescriptor>>,
    fronted: Mutex<HashSet<Platform>>,
    ws_tx: Arc<AsyncMutex<Option<WsSink>>>,
    ws_rx: Arc<AsyncMutex<Option<WsSource>>>,
}

impl RelayAdapter {
    pub fn new(relay_url: impl Into<String>, bearer_token: Option<String>) -> Self {
        Self {
            relay_url: relay_url.into(),
            bearer_token,
            descriptor: Mutex::new(None),
            fronted: Mutex::new(HashSet::new()),
            ws_tx: Arc::new(AsyncMutex::new(None)),
            ws_rx: Arc::new(AsyncMutex::new(None)),
        }
    }

    pub fn fronts_platform(&self, platform: Platform) -> bool {
        self.fronted.lock().contains(&platform)
    }

    pub fn capability_descriptor(&self) -> Option<CapabilityDescriptor> {
        self.descriptor.lock().clone()
    }

    /// Send an outbound message explicitly targeting a fronted `logical_platform`.
    pub async fn send_for_platform(
        &self,
        logical_platform: Platform,
        chat_id: &str,
        content: &str,
        metadata: Option<&Value>,
    ) -> Result<SendResult, String> {
        let frame = json!({
            "type": "outbound_message",
            "platform": logical_platform.as_str(),
            "chat_id": chat_id,
            "content": content,
            "metadata": metadata.cloned().unwrap_or(Value::Null),
        });
        {
            let mut tx_guard = self.ws_tx.lock().await;
            let tx = tx_guard
                .as_mut()
                .ok_or_else(|| "relay transport is not connected".to_string())?;
            tx.send(WsMessage::Text(frame.to_string().into()))
                .await
                .map_err(|e| format!("relay ws send failed: {e}"))?;
        }

        let mut rx_guard = self.ws_rx.lock().await;
        if let Some(rx) = rx_guard.as_mut()
            && let Some(Ok(WsMessage::Text(txt))) = rx.next().await
            && let Ok(val) = serde_json::from_str::<Value>(&txt)
        {
            let ok = val.get("success").and_then(Value::as_bool).unwrap_or(true);
            let msg_id = val
                .get("message_id")
                .and_then(Value::as_str)
                .map(str::to_string);
            let err = val.get("error").and_then(Value::as_str).map(str::to_string);
            return Ok(SendResult {
                success: ok,
                message_id: msg_id,
                error: err,
            });
        }
        Ok(SendResult::err("no outbound_result received from relay"))
    }
}

#[async_trait]
impl PlatformAdapter for RelayAdapter {
    fn platform(&self) -> Platform {
        Platform::Relay
    }

    fn max_message_length(&self) -> usize {
        self.descriptor
            .lock()
            .as_ref()
            .map(|d| d.max_message_length)
            .unwrap_or(4096)
    }

    fn uses_utf16_length(&self) -> bool {
        self.descriptor
            .lock()
            .as_ref()
            .is_some_and(|d| d.length_unit == "utf16")
    }

    async fn connect(&self) -> Result<(), String> {
        let mut req = self
            .relay_url
            .as_str()
            .into_client_request()
            .map_err(|e| format!("invalid relay url: {e}"))?;
        if let Some(tok) = self.bearer_token.as_deref()
            && let Ok(val) = format!("Bearer {tok}").parse()
        {
            req.headers_mut().insert("Authorization", val);
        }

        let (ws_stream, _) = connect_async(req)
            .await
            .map_err(|e| format!("relay ws connect failed: {e}"))?;
        let (tx, mut rx) = ws_stream.split();

        // Read initial handshake descriptor frame if immediately sent by the connector.
        if let Ok(Some(Ok(WsMessage::Text(txt)))) =
            tokio::time::timeout(std::time::Duration::from_secs(2), rx.next()).await
            && let Ok(val) = serde_json::from_str::<Value>(&txt)
            && val.get("type").and_then(Value::as_str) == Some("capability_descriptor")
            && let Ok(desc) = serde_json::from_value::<CapabilityDescriptor>(
                val.get("descriptor").cloned().unwrap_or(Value::Null),
            )
        {
            let mut set = self.fronted.lock();
            set.clear();
            for p in &desc.fronted_platforms {
                set.insert(*p);
            }
            *self.descriptor.lock() = Some(desc);
        }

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
        metadata: Option<&Value>,
    ) -> Result<SendResult, String> {
        self.send_for_platform(Platform::Relay, chat_id, content, metadata)
            .await
    }
}
