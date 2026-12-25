//! `project`, `onboarding`, and `desktop_ui` toolsets (13 tools total):
//! - `project`: `desktop_project`
//! - `onboarding`: `setup_beat`
//! - `desktop_ui` (11): `read_terminal`, `close_terminal`, `desktop_preview`, `drive_preview`,
//!   `annotate_preview`, `read_window_below`, `focus_pane`, `react_to_message`, `gui_tour`,
//!   `show_tip`, `set_theme`.
//!
//! Backed by the `DesktopUiBridge` trait (with `LocalDesktopUiBridge` default) so
//! `tui_gateway` in Fase 7 can bind directly to live GUI sessions.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use hermes_types::Result;
use hermes_types::traits::{Tool, ToolContext};
use hermes_types::wire::{ToolDefinition, ToolResult};
use parking_lot::Mutex;
use serde_json::{Value, json};

/// Bridge trait connecting desktop UI tools to a live GUI renderer (`tui_gateway` in Fase 7).
#[async_trait]
pub trait DesktopUiBridge: Send + Sync {
    async fn invoke(&self, action: &str, args: Value, ctx: &ToolContext) -> Result<Value>;
}

/// Default in-memory local implementation of `DesktopUiBridge` (used in CLI/tests/headless).
#[derive(Default)]
pub struct LocalDesktopUiBridge {
    state: Mutex<BTreeMap<String, Value>>,
}

impl LocalDesktopUiBridge {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> BTreeMap<String, Value> {
        self.state.lock().clone()
    }
}

#[async_trait]
impl DesktopUiBridge for LocalDesktopUiBridge {
    async fn invoke(&self, action: &str, args: Value, _ctx: &ToolContext) -> Result<Value> {
        let mut st = self.state.lock();
        match action {
            "set_theme" => {
                if let Some(theme) = args.get("theme").cloned() {
                    st.insert("theme".to_string(), theme);
                }
            }
            "focus_pane" => {
                if let Some(pane) = args.get("pane").cloned() {
                    st.insert("focused_pane".to_string(), pane);
                }
            }
            "desktop_project" => {
                if let Some(name) = args.get("name").cloned() {
                    st.insert("active_project".to_string(), name);
                }
            }
            "desktop_preview" => {
                if let Some(url) = args.get("url").cloned() {
                    st.insert("preview_url".to_string(), url);
                }
            }
            _ => {
                st.insert(format!("last_{action}"), args.clone());
            }
        }
        Ok(json!({
            "status": "ok",
            "action": action,
            "args": args,
        }))
    }
}

struct DesktopBridgeTool {
    name: &'static str,
    toolset: &'static str,
    description: &'static str,
    parameters: Value,
    bridge: Arc<dyn DesktopUiBridge>,
}

impl DesktopBridgeTool {
    fn new(
        name: &'static str,
        toolset: &'static str,
        description: &'static str,
        parameters: Value,
        bridge: Arc<dyn DesktopUiBridge>,
    ) -> Self {
        Self {
            name,
            toolset,
            description,
            parameters,
            bridge,
        }
    }
}

#[async_trait]
impl Tool for DesktopBridgeTool {
    fn name(&self) -> &str {
        self.name
    }

    fn toolset(&self) -> &str {
        self.toolset
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name.to_string(),
            description: self.description.to_string(),
            parameters: self.parameters.clone(),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolResult> {
        if self.name == "desktop_project" && ctx.is_subagent {
            return Ok(ToolResult::error(
                "desktop_project is not available inside delegated subagents",
            ));
        }
        match self.bridge.invoke(self.name, args, ctx).await {
            Ok(val) => Ok(ToolResult::text(val.to_string())),
            Err(e) => Ok(ToolResult::error(e.to_string())),
        }
    }
}

/// Build all 13 desktop tools (`desktop_project`, `setup_beat`, and all 11 `desktop_ui` tools).
pub fn build_all_desktop_tools(bridge: Arc<dyn DesktopUiBridge>) -> Vec<Arc<dyn Tool>> {
    vec![
        // project (1)
        Arc::new(DesktopBridgeTool::new(
            "desktop_project",
            "project",
            "Create, list, or switch named Desktop Projects (workspaces).",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "create", "switch", "current"] },
                    "name": { "type": "string" },
                    "path": { "type": "string" }
                },
                "required": ["action"]
            }),
            Arc::clone(&bridge),
        )),
        // onboarding (1)
        Arc::new(DesktopBridgeTool::new(
            "setup_beat",
            "onboarding",
            "Present a first-run onboarding card beat in the Desktop UI.",
            json!({
                "type": "object",
                "properties": {
                    "beat": { "type": "string" },
                    "payload": { "type": "object" }
                },
                "required": ["beat"]
            }),
            Arc::clone(&bridge),
        )),
        // desktop_ui (11)
        Arc::new(DesktopBridgeTool::new(
            "read_terminal",
            "desktop_ui",
            "Read visible scrollback from an in-app desktop terminal pane.",
            json!({
                "type": "object",
                "properties": {
                    "terminal_id": { "type": "string" },
                    "lines": { "type": "integer" }
                }
            }),
            Arc::clone(&bridge),
        )),
        Arc::new(DesktopBridgeTool::new(
            "close_terminal",
            "desktop_ui",
            "Close an in-app desktop terminal pane.",
            json!({
                "type": "object",
                "properties": { "terminal_id": { "type": "string" } },
                "required": ["terminal_id"]
            }),
            Arc::clone(&bridge),
        )),
        Arc::new(DesktopBridgeTool::new(
            "desktop_preview",
            "desktop_ui",
            "Open or update the in-app desktop live preview pane for a URL or local file.",
            json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string" },
                    "title": { "type": "string" }
                },
                "required": ["url"]
            }),
            Arc::clone(&bridge),
        )),
        Arc::new(DesktopBridgeTool::new(
            "drive_preview",
            "desktop_ui",
            "Interact with the in-app desktop preview pane (click, type, evaluate).",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string" },
                    "selector": { "type": "string" },
                    "text": { "type": "string" }
                },
                "required": ["action"]
            }),
            Arc::clone(&bridge),
        )),
        Arc::new(DesktopBridgeTool::new(
            "annotate_preview",
            "desktop_ui",
            "Highlight or annotate elements inside the desktop preview pane.",
            json!({
                "type": "object",
                "properties": {
                    "selector": { "type": "string" },
                    "label": { "type": "string" }
                },
                "required": ["selector"]
            }),
            Arc::clone(&bridge),
        )),
        Arc::new(DesktopBridgeTool::new(
            "read_window_below",
            "desktop_ui",
            "Inspect metadata/content of the window directly beneath the Hermes desktop overlay.",
            json!({ "type": "object", "properties": {} }),
            Arc::clone(&bridge),
        )),
        Arc::new(DesktopBridgeTool::new(
            "focus_pane",
            "desktop_ui",
            "Focus a specific pane in the Desktop UI (chat, terminal, preview, files).",
            json!({
                "type": "object",
                "properties": { "pane": { "type": "string" } },
                "required": ["pane"]
            }),
            Arc::clone(&bridge),
        )),
        Arc::new(DesktopBridgeTool::new(
            "react_to_message",
            "desktop_ui",
            "Add an emoji reaction to a chat message in the Desktop UI.",
            json!({
                "type": "object",
                "properties": {
                    "message_id": { "type": "string" },
                    "emoji": { "type": "string" }
                },
                "required": ["message_id", "emoji"]
            }),
            Arc::clone(&bridge),
        )),
        Arc::new(DesktopBridgeTool::new(
            "gui_tour",
            "desktop_ui",
            "Trigger an interactive Desktop UI tour step.",
            json!({
                "type": "object",
                "properties": { "step": { "type": "string" } },
                "required": ["step"]
            }),
            Arc::clone(&bridge),
        )),
        Arc::new(DesktopBridgeTool::new(
            "show_tip",
            "desktop_ui",
            "Display a contextual tip banner or toast in the Desktop UI.",
            json!({
                "type": "object",
                "properties": { "message": { "type": "string" } },
                "required": ["message"]
            }),
            Arc::clone(&bridge),
        )),
        Arc::new(DesktopBridgeTool::new(
            "set_theme",
            "desktop_ui",
            "Switch the Desktop UI color theme/skin.",
            json!({
                "type": "object",
                "properties": { "theme": { "type": "string" } },
                "required": ["theme"]
            }),
            bridge,
        )),
    ]
}
