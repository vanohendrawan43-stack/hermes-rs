//! Agent-to-Agent (A2A) protocol adapter mirrored from
//! `./reference/hermes-agent/plugins/platforms/a2a/`.
//!
//! - Env vars: `A2A_ENDPOINT_URL`, `A2A_AGENT_NAME`, `A2A_TOKEN`
//! - `/.well-known/agent.json` Agent Card discovery + JSON-RPC 2.0 `tasks/send` & `tasks/get`

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::adapter::{PlatformAdapter, SendResult};
use crate::platforms::build_http_client;
use crate::session::Platform;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCard {
    pub name: String,
    pub url: String,
    pub version: String,
    #[serde(default)]
    pub capabilities: Value,
}

pub struct A2aAdapter {
    endpoint_url: String,
    agent_name: String,
    token: Option<String>,
    client: reqwest::Client,
}

impl A2aAdapter {
    pub fn new(
        endpoint_url: impl Into<String>,
        agent_name: Option<String>,
        token: Option<String>,
    ) -> Self {
        let base = endpoint_url.into().trim_end_matches('/').to_string();
        let client = build_http_client(&base);
        Self {
            endpoint_url: base,
            agent_name: agent_name.unwrap_or_else(|| "hermes-agent".to_string()),
            token,
            client,
        }
    }

    pub fn from_env() -> Option<Self> {
        let url = std::env::var("A2A_ENDPOINT_URL").ok()?;
        if url.trim().is_empty() {
            return None;
        }
        let name = std::env::var("A2A_AGENT_NAME")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let tok = std::env::var("A2A_TOKEN")
            .ok()
            .filter(|s| !s.trim().is_empty());
        Some(Self::new(url.trim(), name, tok))
    }

    pub fn local_agent_card(&self) -> AgentCard {
        AgentCard {
            name: self.agent_name.clone(),
            url: self.endpoint_url.clone(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            capabilities: json!({ "streaming": false, "pushNotifications": false }),
        }
    }

    /// Fetch remote peer's `/.well-known/agent.json` Agent Card.
    pub async fn fetch_agent_card(&self) -> Result<AgentCard, String> {
        let url = format!("{}/.well-known/agent.json", self.endpoint_url);
        let mut req = self.client.get(&url);
        if let Some(ref tok) = self.token {
            req = req.bearer_auth(tok);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("a2a agent card fetch failed: {e}"))?;
        resp.json::<AgentCard>()
            .await
            .map_err(|e| format!("a2a agent card parse failed: {e}"))
    }

    /// Call JSON-RPC 2.0 `tasks/get` on the remote A2A peer.
    pub async fn get_task_status(&self, task_id: &str) -> Result<Value, String> {
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tasks/get",
            "params": { "id": task_id }
        });
        let mut req = self.client.post(&self.endpoint_url).json(&body);
        if let Some(ref tok) = self.token {
            req = req.bearer_auth(tok);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("a2a tasks/get failed: {e}"))?;
        resp.json::<Value>().await.map_err(|e| e.to_string())
    }
}

#[async_trait]
impl PlatformAdapter for A2aAdapter {
    fn platform(&self) -> Platform {
        Platform::A2a
    }

    fn max_message_length(&self) -> usize {
        32_768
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
        let task_id = if chat_id.is_empty() {
            format!("task_{}", Uuid::new_v4().simple())
        } else {
            chat_id.to_string()
        };
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tasks/send",
            "params": {
                "id": task_id,
                "message": {
                    "role": "user",
                    "parts": [{ "type": "text", "text": content }]
                }
            }
        });
        let mut req = self.client.post(&self.endpoint_url).json(&body);
        if let Some(ref tok) = self.token {
            req = req.bearer_auth(tok);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("a2a tasks/send failed: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            return Ok(SendResult::err(format!("HTTP {status}: {txt}")));
        }
        let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
        let id = val
            .get("result")
            .and_then(|r| r.get("id"))
            .and_then(Value::as_str)
            .unwrap_or(&task_id)
            .to_string();
        Ok(SendResult::ok(id))
    }
}
