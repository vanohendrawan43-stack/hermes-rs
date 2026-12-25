//! Core `terminal` toolset: `terminal` and `process_manage`, wired to `TerminalBackend`
//! and `ApprovalGate::check_command`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hermes_sandbox::{ExecRequest, TerminalBackend};
use hermes_types::Result;
use hermes_types::redaction::Redactor;
use hermes_types::traits::{ApprovalDecision, ApprovalGate, Tool, ToolContext};
use hermes_types::wire::{ToolDefinition, ToolResult};
use parking_lot::Mutex;
use serde_json::{Value, json};

fn redact_sensitive_text(input: &str) -> String {
    Redactor::default().redact_text(input)
}

const FOREGROUND_MAX_TIMEOUT_SECS: u64 = 600;
const DEFAULT_TERMINAL_TIMEOUT_SECS: u64 = 120;

/// Shared registry of background process IDs started via `terminal(background=true)`.
#[derive(Default)]
pub struct BackgroundProcessIndex {
    ids: Mutex<BTreeMap<String, String>>,
}

impl BackgroundProcessIndex {
    pub fn record(&self, id: String, command: String) {
        self.ids.lock().insert(id, command);
    }

    pub fn list(&self) -> Vec<(String, String)> {
        self.ids
            .lock()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    pub fn resolve_prefix(&self, prefix: &str) -> Option<String> {
        let map = self.ids.lock();
        if map.contains_key(prefix) {
            return Some(prefix.to_string());
        }
        let matches: Vec<&String> = map.keys().filter(|k| k.starts_with(prefix)).collect();
        if matches.len() == 1 {
            Some(matches[0].clone())
        } else {
            None
        }
    }
}

/// `terminal` tool: execute shell commands in the configured `TerminalBackend`.
pub struct TerminalTool {
    backend: Arc<dyn TerminalBackend>,
    approval_gate: Option<Arc<dyn ApprovalGate>>,
    bg_index: Arc<BackgroundProcessIndex>,
}

impl TerminalTool {
    pub fn new(
        backend: Arc<dyn TerminalBackend>,
        approval_gate: Option<Arc<dyn ApprovalGate>>,
        bg_index: Arc<BackgroundProcessIndex>,
    ) -> Self {
        Self {
            backend,
            approval_gate,
            bg_index,
        }
    }
}

#[async_trait]
impl Tool for TerminalTool {
    fn name(&self) -> &str {
        "terminal"
    }

    fn toolset(&self) -> &str {
        "terminal"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "terminal".to_string(),
            description: "Run a shell command in the configured terminal backend (supports foreground timeout and background=true).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Shell command to execute" },
                    "workdir": { "type": "string", "description": "Optional working directory override" },
                    "timeout": { "type": "integer", "description": "Max foreground timeout in seconds (default 120, max 600)" },
                    "background": { "type": "boolean", "description": "Run in background and return a process session_id" }
                },
                "required": ["command"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolResult> {
        let Some(command) = args
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(ToolResult::error("missing required parameter `command`"));
        };

        if let Some(gate) = &self.approval_gate {
            let decision = gate.check_command(command, ctx).await?;
            if let ApprovalDecision::Deny { reason } = decision {
                return Ok(ToolResult::error(format!(
                    "command denied by approval gate: {reason}"
                )));
            }
        }

        let workdir = args
            .get("workdir")
            .or_else(|| args.get("cwd"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let background = args
            .get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        if background {
            return match self
                .backend
                .start_process(command, workdir.as_deref())
                .await
            {
                Ok(proc_id) => {
                    self.bg_index.record(proc_id.clone(), command.to_string());
                    Ok(ToolResult::text(
                        json!({
                            "session_id": proc_id,
                            "status": "running",
                            "command": command,
                        })
                        .to_string(),
                    ))
                }
                Err(e) => Ok(ToolResult::error(format!(
                    "failed to start background process: {}",
                    redact_sensitive_text(&e.to_string())
                ))),
            };
        }

        let timeout_secs = args
            .get("timeout")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_TERMINAL_TIMEOUT_SECS)
            .clamp(1, FOREGROUND_MAX_TIMEOUT_SECS);

        let mut req = ExecRequest::new(command);
        req.cwd = workdir.or_else(|| Some(ctx.cwd.to_string_lossy().to_string()));
        req.timeout = Duration::from_secs(timeout_secs);
        req.cancel = ctx.cancel_token.clone();

        match self.backend.execute(req).await {
            Ok(out) => {
                let redacted = redact_sensitive_text(&out.output);
                Ok(ToolResult::text(
                    json!({
                        "output": redacted,
                        "exit_code": out.returncode,
                        "timed_out": out.timed_out,
                        "interrupted": out.interrupted,
                        "cwd": out.cwd,
                    })
                    .to_string(),
                ))
            }
            Err(e) => Ok(ToolResult::error(format!(
                "terminal execution failed: {}",
                redact_sensitive_text(&e.to_string())
            ))),
        }
    }
}

/// `process_manage` tool: manage background processes started by `terminal(background=true)`.
pub struct ProcessManageTool {
    backend: Arc<dyn TerminalBackend>,
    bg_index: Arc<BackgroundProcessIndex>,
}

impl ProcessManageTool {
    pub fn new(backend: Arc<dyn TerminalBackend>, bg_index: Arc<BackgroundProcessIndex>) -> Self {
        Self { backend, bg_index }
    }
}

#[async_trait]
impl Tool for ProcessManageTool {
    fn name(&self) -> &str {
        "process_manage"
    }

    fn toolset(&self) -> &str {
        "terminal"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "process_manage".to_string(),
            description: "List, poll, read log, wait on, send stdin to, or kill background terminal processes.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "poll", "log", "wait", "kill", "write", "submit", "close"]
                    },
                    "session_id": { "type": "string", "description": "Background process ID or unique prefix" },
                    "data": { "type": "string", "description": "Stdin text for write/submit" },
                    "timeout": { "type": "integer", "description": "Max seconds for wait" },
                    "offset": { "type": "integer", "description": "Line offset for log" },
                    "limit": { "type": "integer", "description": "Max lines for log" }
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

        if action == "list" {
            let mut processes = Vec::new();
            for (id, cmd) in self.bg_index.list() {
                if let Ok(st) = self.backend.poll_process(&id).await {
                    processes.push(json!({
                        "session_id": st.id,
                        "command": cmd,
                        "running": st.running,
                        "exit_code": st.exit_code,
                    }));
                }
            }
            return Ok(ToolResult::text(
                json!({ "processes": processes }).to_string(),
            ));
        }

        let Some(raw_sid) = args.get("session_id").and_then(Value::as_str) else {
            return Ok(ToolResult::error(format!(
                "session_id is required for action '{action}'"
            )));
        };
        let sid = self
            .bg_index
            .resolve_prefix(raw_sid)
            .unwrap_or_else(|| raw_sid.to_string());

        match action {
            "poll" => match self.backend.poll_process(&sid).await {
                Ok(st) => Ok(ToolResult::text(
                    json!({
                        "session_id": st.id,
                        "running": st.running,
                        "exit_code": st.exit_code,
                        "output": redact_sensitive_text(&st.output),
                    })
                    .to_string(),
                )),
                Err(e) => Ok(ToolResult::error(e.to_string())),
            },
            "log" => match self.backend.poll_process(&sid).await {
                Ok(st) => {
                    let lines: Vec<&str> = st.output.lines().collect();
                    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(200) as usize;
                    let offset = args
                        .get("offset")
                        .and_then(Value::as_u64)
                        .map(|o| o as usize)
                        .unwrap_or_else(|| lines.len().saturating_sub(limit));
                    let slice = &lines[offset.min(lines.len())..(offset + limit).min(lines.len())];
                    Ok(ToolResult::text(
                        json!({
                            "session_id": st.id,
                            "running": st.running,
                            "exit_code": st.exit_code,
                            "total_lines": lines.len(),
                            "output": redact_sensitive_text(&slice.join("\n")),
                        })
                        .to_string(),
                    ))
                }
                Err(e) => Ok(ToolResult::error(e.to_string())),
            },
            "wait" => {
                let wait_secs = args.get("timeout").and_then(Value::as_u64).unwrap_or(30);
                let deadline = Instant::now() + Duration::from_secs(wait_secs);
                loop {
                    match self.backend.poll_process(&sid).await {
                        Ok(st) => {
                            if !st.running || Instant::now() >= deadline {
                                return Ok(ToolResult::text(
                                    json!({
                                        "session_id": st.id,
                                        "running": st.running,
                                        "exit_code": st.exit_code,
                                        "output": redact_sensitive_text(&st.output),
                                    })
                                    .to_string(),
                                ));
                            }
                        }
                        Err(e) => return Ok(ToolResult::error(e.to_string())),
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
            "write" | "submit" => {
                let mut data = args
                    .get("data")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if action == "submit" && !data.ends_with('\n') {
                    data.push('\n');
                }
                match self.backend.write_stdin(&sid, &data).await {
                    Ok(()) => Ok(ToolResult::text(
                        json!({ "status": "ok", "session_id": sid, "action": action }).to_string(),
                    )),
                    Err(e) => Ok(ToolResult::error(e.to_string())),
                }
            }
            "close" => Ok(ToolResult::text(
                json!({ "status": "ok", "session_id": sid, "action": "close" }).to_string(),
            )),
            "kill" => match self.backend.kill_process(&sid).await {
                Ok(()) => Ok(ToolResult::text(
                    json!({ "status": "killed", "session_id": sid }).to_string(),
                )),
                Err(e) => Ok(ToolResult::error(e.to_string())),
            },
            other => Ok(ToolResult::error(format!(
                "unknown process_manage action '{other}'"
            ))),
        }
    }
}
