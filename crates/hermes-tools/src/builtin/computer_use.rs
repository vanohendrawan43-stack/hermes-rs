//! `computer_use` toolset: `computer_use` HTTP driver client (`cua-driver`)
//! supporting screenshot, click, double_click, type, key, scroll, drag, and move.

use std::time::Duration;

use async_trait::async_trait;
use hermes_types::Result;
use hermes_types::traits::{Tool, ToolContext};
use hermes_types::wire::{ToolDefinition, ToolResult};
use serde_json::{Value, json};

use crate::mcp::http::is_loopback_url;

/// `computer_use` tool: sends background desktop actions to the `cua-driver` HTTP endpoint.
pub struct ComputerUseTool {
    driver_url: Option<String>,
    api_token: Option<String>,
}

impl ComputerUseTool {
    pub fn new(driver_url: Option<String>, api_token: Option<String>) -> Self {
        Self {
            driver_url,
            api_token,
        }
    }
}

#[async_trait]
impl Tool for ComputerUseTool {
    fn name(&self) -> &str {
        "computer_use"
    }

    fn toolset(&self) -> &str {
        "computer_use"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "computer_use".to_string(),
            description: "Control a background desktop via cua-driver (screenshot, click, double_click, type, key, scroll, drag, move).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["screenshot", "click", "double_click", "type", "key", "scroll", "drag", "move", "wait"]
                    },
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "to_x": { "type": "integer" },
                    "to_y": { "type": "integer" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "text": { "type": "string" },
                    "key": { "type": "string" },
                    "delta_x": { "type": "integer" },
                    "delta_y": { "type": "integer" }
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
        let base = self
            .driver_url
            .clone()
            .or_else(|| {
                std::env::var("CUA_DRIVER_URL")
                    .ok()
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| "http://127.0.0.1:8787".to_string());
        let url = format!("{}/action", base.trim_end_matches('/'));

        let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(30));
        if is_loopback_url(&url) {
            builder = builder.no_proxy();
        }
        let client = match builder.build() {
            Ok(c) => c,
            Err(e) => return Ok(ToolResult::error(e.to_string())),
        };

        let mut req = client.post(&url).json(&args);
        if let Some(tok) = &self.api_token
            && !tok.is_empty()
        {
            req = req.bearer_auth(tok);
        }

        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                let body = resp.text().await.unwrap_or_default();
                Ok(ToolResult::text(body))
            }
            Ok(resp) => Ok(ToolResult::error(format!(
                "cua-driver action '{action}' returned HTTP {}",
                resp.status().as_u16()
            ))),
            Err(e) => Ok(ToolResult::error(format!(
                "cua-driver action '{action}' failed: {e}"
            ))),
        }
    }
}
