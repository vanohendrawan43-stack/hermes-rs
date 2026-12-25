//! `code_execution` toolset: `execute_code` (isolated script execution via `TerminalBackend`
//! with 50 KB 40%/60% head/tail stdout truncation and secret redaction).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use hermes_sandbox::{ExecRequest, TerminalBackend};
use hermes_types::Result;
use hermes_types::redaction::Redactor;
use hermes_types::traits::{Tool, ToolContext};
use hermes_types::wire::{ToolDefinition, ToolResult};
use serde_json::{Value, json};
use uuid::Uuid;

const DEFAULT_CODE_EXEC_TIMEOUT_SECS: u64 = 300;
const MAX_STDOUT_BYTES: usize = 50_000;

fn truncate_head_tail(text: &str, max_bytes: usize) -> (String, bool, usize) {
    let total = text.len();
    if total <= max_bytes {
        return (text.to_string(), false, total);
    }
    let head_bytes = (max_bytes * 40) / 100;
    let tail_bytes = max_bytes.saturating_sub(head_bytes);
    let head: String = text
        .char_indices()
        .take_while(|(i, _)| *i < head_bytes)
        .map(|(_, c)| c)
        .collect();
    let tail_start = text.len().saturating_sub(tail_bytes);
    let tail_slice = text
        .char_indices()
        .find(|(i, _)| *i >= tail_start)
        .map(|(i, _)| &text[i..])
        .unwrap_or("");
    let omitted = total.saturating_sub(head.len() + tail_slice.len());
    (
        format!(
            "{head}\n\n[... {omitted} bytes omitted (total {total} bytes) ...]\n\n{tail_slice}"
        ),
        true,
        total,
    )
}

/// `execute_code` tool: run Python or shell scripts inside the active `TerminalBackend`.
pub struct ExecuteCodeTool {
    backend: Arc<dyn TerminalBackend>,
}

impl ExecuteCodeTool {
    pub fn new(backend: Arc<dyn TerminalBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl Tool for ExecuteCodeTool {
    fn name(&self) -> &str {
        "execute_code"
    }

    fn toolset(&self) -> &str {
        "code_execution"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "execute_code".to_string(),
            description: "Execute a Python (or shell) script in the sandboxed terminal backend and return its stdout/exit_code.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "code": { "type": "string", "description": "Script source code to execute" },
                    "language": { "type": "string", "enum": ["python", "shell"], "description": "Runtime language (default 'python')" },
                    "timeout": { "type": "integer", "description": "Timeout in seconds (default 300)" }
                },
                "required": ["code"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolResult> {
        let Some(code) = args
            .get("code")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        else {
            return Ok(ToolResult::error("missing required parameter `code`"));
        };
        let language = args
            .get("language")
            .and_then(Value::as_str)
            .unwrap_or("python");
        let timeout_secs = args
            .get("timeout")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_CODE_EXEC_TIMEOUT_SECS)
            .clamp(1, 600);

        let command = if language.eq_ignore_ascii_case("shell") {
            code.to_string()
        } else if self.backend.uses_host_filesystem() {
            let script_path =
                std::env::temp_dir().join(format!("hermes_exec_{}.py", Uuid::new_v4().simple()));
            if let Err(e) = std::fs::write(&script_path, code) {
                return Ok(ToolResult::error(format!(
                    "failed to write temporary script: {e}"
                )));
            }
            let p = script_path.to_string_lossy().to_string();
            if cfg!(windows) {
                format!(
                    "$p = '{}'; try {{ python $p }} finally {{ Remove-Item -Force -ErrorAction SilentlyContinue $p }}",
                    p.replace('\'', "''")
                )
            } else {
                format!(
                    "python3 '{}' ; rc=$?; rm -f '{}'; exit $rc",
                    p.replace('\'', "'\\''"),
                    p.replace('\'', "'\\''")
                )
            }
        } else {
            format!("python3 - <<'__HERMES_EOF__'\n{code}\n__HERMES_EOF__")
        };

        let mut req = ExecRequest::new(command);
        req.cwd = Some(ctx.cwd.to_string_lossy().to_string());
        req.timeout = Duration::from_secs(timeout_secs);
        req.cancel = ctx.cancel_token.clone();

        match self.backend.execute(req).await {
            Ok(out) => {
                let redacted = Redactor::default().redact_text(&out.output);
                let (stdout, truncated, total_bytes) =
                    truncate_head_tail(&redacted, MAX_STDOUT_BYTES);
                Ok(ToolResult::text(
                    json!({
                        "stdout": stdout,
                        "exit_code": out.returncode,
                        "timed_out": out.timed_out,
                        "stdout_truncated": truncated,
                        "stdout_bytes_total": total_bytes,
                    })
                    .to_string(),
                ))
            }
            Err(e) => Ok(ToolResult::error(format!("execute_code failed: {e}"))),
        }
    }
}
