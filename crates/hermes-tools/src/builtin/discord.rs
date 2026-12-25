//! `discord` & `discord_admin` toolsets: Discord REST API v10 clients
//! mirrored from `./reference/hermes-agent/tools/discord_tool.py`.

use std::time::Duration;

use async_trait::async_trait;
use hermes_types::Result;
use hermes_types::traits::{Tool, ToolContext};
use hermes_types::wire::{ToolDefinition, ToolResult};
use serde_json::{Value, json};

use crate::mcp::http::is_loopback_url;

fn discord_client(base_url: &str) -> std::result::Result<reqwest::Client, reqwest::Error> {
    let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(30));
    if is_loopback_url(base_url) {
        builder = builder.no_proxy();
    }
    builder.build()
}

fn resolve_discord_base(override_url: &Option<String>) -> String {
    override_url
        .clone()
        .unwrap_or_else(|| "https://discord.com/api/v10".to_string())
}

fn resolve_discord_token(override_tok: &Option<String>) -> Option<String> {
    override_tok
        .clone()
        .or_else(|| std::env::var("DISCORD_BOT_TOKEN").ok())
        .filter(|s| !s.trim().is_empty())
}

/// `discord` tool: read messages, send messages, react, and create threads.
pub struct DiscordTool {
    base_url: Option<String>,
    bot_token: Option<String>,
}

impl DiscordTool {
    pub fn new(base_url: Option<String>, bot_token: Option<String>) -> Self {
        Self {
            base_url,
            bot_token,
        }
    }
}

#[async_trait]
impl Tool for DiscordTool {
    fn name(&self) -> &str {
        "discord"
    }

    fn toolset(&self) -> &str {
        "discord"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "discord".to_string(),
            description: "Read Discord channel messages, send messages, or create threads via Discord REST API.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["fetch_messages", "send_message", "create_thread"] },
                    "channel_id": { "type": "string" },
                    "content": { "type": "string" },
                    "name": { "type": "string" },
                    "limit": { "type": "integer" }
                },
                "required": ["action", "channel_id"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolResult> {
        let Some(token) = resolve_discord_token(&self.bot_token) else {
            return Ok(ToolResult::error("DISCORD_BOT_TOKEN is not configured"));
        };
        let Some(action) = args.get("action").and_then(Value::as_str) else {
            return Ok(ToolResult::error("missing required parameter `action`"));
        };
        let Some(channel_id) = args.get("channel_id").and_then(Value::as_str) else {
            return Ok(ToolResult::error("missing required parameter `channel_id`"));
        };
        let base = resolve_discord_base(&self.base_url);
        let client = match discord_client(&base) {
            Ok(c) => c,
            Err(e) => return Ok(ToolResult::error(e.to_string())),
        };
        let auth = format!("Bot {token}");

        let resp = match action {
            "fetch_messages" => {
                let limit = args
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(20)
                    .clamp(1, 100);
                client
                    .get(format!("{base}/channels/{channel_id}/messages"))
                    .header("Authorization", auth)
                    .query(&[("limit", limit.to_string())])
                    .send()
                    .await
            }
            "send_message" => {
                let content = args.get("content").and_then(Value::as_str).unwrap_or("");
                client
                    .post(format!("{base}/channels/{channel_id}/messages"))
                    .header("Authorization", auth)
                    .json(&json!({ "content": content }))
                    .send()
                    .await
            }
            "create_thread" => {
                let name = args.get("name").and_then(Value::as_str).unwrap_or("thread");
                client
                    .post(format!("{base}/channels/{channel_id}/threads"))
                    .header("Authorization", auth)
                    .json(&json!({ "name": name, "type": 11 }))
                    .send()
                    .await
            }
            other => {
                return Ok(ToolResult::error(format!(
                    "unknown discord action '{other}'"
                )));
            }
        };

        match resp {
            Ok(r) if r.status().is_success() => {
                let body = r.text().await.unwrap_or_default();
                Ok(ToolResult::text(body))
            }
            Ok(r) => Ok(ToolResult::error(format!(
                "Discord API returned HTTP {}",
                r.status().as_u16()
            ))),
            Err(e) => Ok(ToolResult::error(format!(
                "Discord API request failed: {e}"
            ))),
        }
    }
}

/// `discord_admin` tool: list guild channels/roles, pin messages, and assign roles.
pub struct DiscordAdminTool {
    base_url: Option<String>,
    bot_token: Option<String>,
}

impl DiscordAdminTool {
    pub fn new(base_url: Option<String>, bot_token: Option<String>) -> Self {
        Self {
            base_url,
            bot_token,
        }
    }
}

#[async_trait]
impl Tool for DiscordAdminTool {
    fn name(&self) -> &str {
        "discord_admin"
    }

    fn toolset(&self) -> &str {
        "discord_admin"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "discord_admin".to_string(),
            description:
                "Discord server administration: list channels/roles, pin messages, assign roles."
                    .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list_channels", "list_roles", "pin_message", "assign_role"] },
                    "guild_id": { "type": "string" },
                    "channel_id": { "type": "string" },
                    "message_id": { "type": "string" },
                    "user_id": { "type": "string" },
                    "role_id": { "type": "string" }
                },
                "required": ["action"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolResult> {
        let Some(token) = resolve_discord_token(&self.bot_token) else {
            return Ok(ToolResult::error("DISCORD_BOT_TOKEN is not configured"));
        };
        let Some(action) = args.get("action").and_then(Value::as_str) else {
            return Ok(ToolResult::error("missing required parameter `action`"));
        };
        let base = resolve_discord_base(&self.base_url);
        let client = match discord_client(&base) {
            Ok(c) => c,
            Err(e) => return Ok(ToolResult::error(e.to_string())),
        };
        let auth = format!("Bot {token}");

        let resp = match action {
            "list_channels" => {
                let Some(gid) = args.get("guild_id").and_then(Value::as_str) else {
                    return Ok(ToolResult::error("missing `guild_id`"));
                };
                client
                    .get(format!("{base}/guilds/{gid}/channels"))
                    .header("Authorization", auth)
                    .send()
                    .await
            }
            "list_roles" => {
                let Some(gid) = args.get("guild_id").and_then(Value::as_str) else {
                    return Ok(ToolResult::error("missing `guild_id`"));
                };
                client
                    .get(format!("{base}/guilds/{gid}/roles"))
                    .header("Authorization", auth)
                    .send()
                    .await
            }
            "pin_message" => {
                let Some(cid) = args.get("channel_id").and_then(Value::as_str) else {
                    return Ok(ToolResult::error("missing `channel_id`"));
                };
                let Some(mid) = args.get("message_id").and_then(Value::as_str) else {
                    return Ok(ToolResult::error("missing `message_id`"));
                };
                client
                    .put(format!("{base}/channels/{cid}/pins/{mid}"))
                    .header("Authorization", auth)
                    .send()
                    .await
            }
            "assign_role" => {
                let Some(gid) = args.get("guild_id").and_then(Value::as_str) else {
                    return Ok(ToolResult::error("missing `guild_id`"));
                };
                let Some(uid) = args.get("user_id").and_then(Value::as_str) else {
                    return Ok(ToolResult::error("missing `user_id`"));
                };
                let Some(rid) = args.get("role_id").and_then(Value::as_str) else {
                    return Ok(ToolResult::error("missing `role_id`"));
                };
                client
                    .put(format!("{base}/guilds/{gid}/members/{uid}/roles/{rid}"))
                    .header("Authorization", auth)
                    .send()
                    .await
            }
            other => {
                return Ok(ToolResult::error(format!(
                    "unknown discord_admin action '{other}'"
                )));
            }
        };

        match resp {
            Ok(r) if r.status().is_success() => {
                let body = r.text().await.unwrap_or_default();
                Ok(ToolResult::text(if body.is_empty() {
                    json!({ "status": "ok", "action": action }).to_string()
                } else {
                    body
                }))
            }
            Ok(r) => Ok(ToolResult::error(format!(
                "Discord Admin API returned HTTP {}",
                r.status().as_u16()
            ))),
            Err(e) => Ok(ToolResult::error(format!("Discord Admin API failed: {e}"))),
        }
    }
}
