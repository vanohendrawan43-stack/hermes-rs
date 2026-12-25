//! Core `memory` toolset: `memory` wired to `hermes-memory::files::MemoryStore`
//! and `ApprovalGate::check_write`.

use std::sync::Arc;

use async_trait::async_trait;
use hermes_memory::files::{MemoryOp, MemoryStore, MemoryTarget};
use hermes_types::Result;
use hermes_types::traits::{ApprovalDecision, ApprovalGate, Tool, ToolContext};
use hermes_types::wire::{ToolDefinition, ToolResult};
use parking_lot::Mutex;
use serde_json::{Value, json};

/// `memory` tool: add, replace/patch, or remove curated entries in `MEMORY.md` or `USER.md`.
pub struct MemoryTool {
    store: Arc<Mutex<MemoryStore>>,
    approval_gate: Option<Arc<dyn ApprovalGate>>,
}

impl MemoryTool {
    pub fn new(
        store: Arc<Mutex<MemoryStore>>,
        approval_gate: Option<Arc<dyn ApprovalGate>>,
    ) -> Self {
        Self {
            store,
            approval_gate,
        }
    }
}

fn parse_target(args: &Value) -> MemoryTarget {
    match args.get("target").and_then(Value::as_str) {
        Some("user") => MemoryTarget::User,
        _ => MemoryTarget::Memory,
    }
}

fn parse_single_op(obj: &Value) -> std::result::Result<MemoryOp, String> {
    let action = obj
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    match action.as_str() {
        "add" => {
            let content = obj
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `content` for action='add'".to_string())?;
            Ok(MemoryOp::Add {
                content: content.to_string(),
            })
        }
        "replace" | "patch" => {
            let old_text = obj
                .get("old_text")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `old_text` for action='replace'".to_string())?;
            let content = obj
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `content` for action='replace'".to_string())?;
            Ok(MemoryOp::Patch {
                old_text: old_text.to_string(),
                content: content.to_string(),
            })
        }
        "remove" => {
            let old_text = obj
                .get("old_text")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `old_text` for action='remove'".to_string())?;
            Ok(MemoryOp::Remove {
                old_text: old_text.to_string(),
            })
        }
        other => Err(format!(
            "unknown memory action '{other}' (expected add, replace, or remove)"
        )),
    }
}

#[async_trait]
impl Tool for MemoryTool {
    fn name(&self) -> &str {
        "memory"
    }

    fn toolset(&self) -> &str {
        "memory"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "memory".to_string(),
            description: "Persist durable notes to MEMORY.md or USER.md (actions: add, replace, remove, or atomic operations batch).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "target": { "type": "string", "enum": ["memory", "user"] },
                    "action": { "type": "string", "enum": ["add", "replace", "patch", "remove"] },
                    "content": { "type": "string", "description": "Entry content for add/replace" },
                    "old_text": { "type": "string", "description": "Unique substring identifying existing entry for replace/remove" },
                    "operations": {
                        "type": "array",
                        "description": "Optional atomic batch of {action, content?, old_text?} operations",
                        "items": { "type": "object" }
                    }
                }
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolResult> {
        let target = parse_target(&args);
        let ops: Vec<MemoryOp> = if let Some(arr) = args.get("operations").and_then(Value::as_array)
        {
            let mut parsed = Vec::with_capacity(arr.len());
            for item in arr {
                match parse_single_op(item) {
                    Ok(op) => parsed.push(op),
                    Err(e) => return Ok(ToolResult::error(e)),
                }
            }
            parsed
        } else {
            match parse_single_op(&args) {
                Ok(op) => vec![op],
                Err(e) => return Ok(ToolResult::error(e)),
            }
        };

        if let Some(gate) = &self.approval_gate {
            let combined: String = ops
                .iter()
                .filter_map(|op| match op {
                    MemoryOp::Add { content } | MemoryOp::Patch { content, .. } => {
                        Some(content.as_str())
                    }
                    MemoryOp::Remove { .. } => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            let write_target = format!("memory:{}", target.filename());
            if let ApprovalDecision::Deny { reason } =
                gate.check_write(&write_target, &combined, ctx).await?
            {
                return Ok(ToolResult::error(format!(
                    "memory write denied by approval gate: {reason}"
                )));
            }
        }

        let res = self.store.lock().apply_operations(target, &ops);
        match res {
            Ok(mutation) => Ok(ToolResult::text(
                json!({
                    "status": "ok",
                    "target": target.filename(),
                    "entry_count": mutation.entries.len(),
                    "char_count": mutation.char_count,
                    "char_limit": mutation.char_limit,
                    "scope_version": mutation.scope_version,
                })
                .to_string(),
            )),
            Err(e) => Ok(ToolResult::error(e.to_string())),
        }
    }
}
