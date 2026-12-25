//! `connections` & `catalog` toolsets: `manage_connections` and `manage_catalog`
//! (hard-barrier tools matching `./reference/hermes-agent/tools/connectors/tool.py`).

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use hermes_types::Result;
use hermes_types::traits::{Tool, ToolContext};
use hermes_types::wire::{ToolDefinition, ToolResult};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectorRecord {
    pub id: String,
    pub name: String,
    pub connected: bool,
    pub auth_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogItem {
    pub id: String,
    pub kind: String,
    pub installed: bool,
    pub description: String,
}

/// Shared connector & catalog state store.
#[derive(Default)]
pub struct ConnectorsStore {
    connectors: Mutex<BTreeMap<String, ConnectorRecord>>,
    catalog: Mutex<BTreeMap<String, CatalogItem>>,
}

impl ConnectorsStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn seed_connector(&self, record: ConnectorRecord) {
        self.connectors.lock().insert(record.id.clone(), record);
    }

    pub fn seed_catalog_item(&self, item: CatalogItem) {
        self.catalog.lock().insert(item.id.clone(), item);
    }
}

/// `manage_connections` hard-barrier tool.
pub struct ManageConnectionsTool {
    store: Arc<ConnectorsStore>,
}

impl ManageConnectionsTool {
    pub fn new(store: Arc<ConnectorsStore>) -> Self {
        Self { store }
    }
}

#[async_trait]
impl Tool for ManageConnectionsTool {
    fn name(&self) -> &str {
        "manage_connections"
    }

    fn toolset(&self) -> &str {
        "connections"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "manage_connections".to_string(),
            description: "Inspect remote connector account status, request authorization links, or disconnect an account.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "status", "connect", "disconnect"] },
                    "connector_id": { "type": "string" }
                },
                "required": ["action"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolResult> {
        let Some(action) = args.get("action").and_then(Value::as_str) else {
            return Ok(ToolResult::error("missing required parameter `action`"));
        };
        let mut map = self.store.connectors.lock();
        match action {
            "list" => {
                let items: Vec<&ConnectorRecord> = map.values().collect();
                Ok(ToolResult::text(
                    json!({ "count": items.len(), "connectors": items }).to_string(),
                ))
            }
            "status" | "connect" | "disconnect" => {
                let Some(id) = args.get("connector_id").and_then(Value::as_str) else {
                    return Ok(ToolResult::error(
                        "missing required parameter `connector_id`",
                    ));
                };
                let Some(rec) = map.get_mut(id) else {
                    return Ok(ToolResult::error(format!("connector '{id}' not found")));
                };
                if action == "disconnect" {
                    rec.connected = false;
                }
                Ok(ToolResult::text(
                    json!({
                        "action": action,
                        "connector": rec,
                    })
                    .to_string(),
                ))
            }
            other => Ok(ToolResult::error(format!(
                "unknown manage_connections action '{other}'"
            ))),
        }
    }
}

/// `manage_catalog` hard-barrier tool (GUI catalog install/uninstall requests).
pub struct ManageCatalogTool {
    store: Arc<ConnectorsStore>,
}

impl ManageCatalogTool {
    pub fn new(store: Arc<ConnectorsStore>) -> Self {
        Self { store }
    }
}

#[async_trait]
impl Tool for ManageCatalogTool {
    fn name(&self) -> &str {
        "manage_catalog"
    }

    fn toolset(&self) -> &str {
        "catalog"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "manage_catalog".to_string(),
            description:
                "Search, inspect, install, or uninstall desktop catalog plugins and skills."
                    .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "install", "uninstall"] },
                    "id": { "type": "string" }
                },
                "required": ["action"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolResult> {
        let Some(action) = args.get("action").and_then(Value::as_str) else {
            return Ok(ToolResult::error("missing required parameter `action`"));
        };
        let mut map = self.store.catalog.lock();
        match action {
            "list" => {
                let items: Vec<&CatalogItem> = map.values().collect();
                Ok(ToolResult::text(
                    json!({ "count": items.len(), "items": items }).to_string(),
                ))
            }
            "install" | "uninstall" => {
                let Some(id) = args.get("id").and_then(Value::as_str) else {
                    return Ok(ToolResult::error("missing required parameter `id`"));
                };
                let Some(item) = map.get_mut(id) else {
                    return Ok(ToolResult::error(format!("catalog item '{id}' not found")));
                };
                item.installed = action == "install";
                Ok(ToolResult::text(
                    json!({ "status": action, "item": item }).to_string(),
                ))
            }
            other => Ok(ToolResult::error(format!(
                "unknown manage_catalog action '{other}'"
            ))),
        }
    }
}
