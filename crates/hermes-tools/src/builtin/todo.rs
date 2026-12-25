//! Core `todo` toolset: `todo_list` per-session revisioned checklist store
//! mirrored from `./reference/hermes-agent/tools/todo_tool.py`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use hermes_types::Result;
use hermes_types::traits::{Tool, ToolContext};
use hermes_types::wire::{ToolDefinition, ToolResult};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const MAX_TODO_ITEMS: usize = 256;
pub const MAX_TODO_CONTENT_CHARS: usize = 4000;
const VALID_STATUSES: &[&str] = &["pending", "in_progress", "completed", "cancelled"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    pub id: String,
    pub content: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionTodoState {
    pub items: Vec<TodoItem>,
    pub revision: u64,
}

/// Thread-safe per-session todo checklist store.
#[derive(Debug, Default)]
pub struct TodoStore {
    sessions: Mutex<HashMap<String, SessionTodoState>>,
}

impl TodoStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self, session_id: &str) -> SessionTodoState {
        self.sessions
            .lock()
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn write(
        &self,
        session_id: &str,
        raw_todos: &[Value],
        merge: bool,
    ) -> std::result::Result<SessionTodoState, String> {
        let mut parsed = Vec::with_capacity(raw_todos.len());
        let mut seen_ids = HashSet::new();

        for (idx, item) in raw_todos.iter().enumerate() {
            let id = item
                .get("id")
                .and_then(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .or_else(|| v.as_u64().map(|n| n.to_string()))
                })
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| (idx + 1).to_string());
            if !seen_ids.insert(id.clone()) {
                continue;
            }
            let content = item
                .get("content")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !merge && content.is_empty() {
                return Err(format!("todo item '{id}' requires non-empty `content`"));
            }
            let status = item
                .get("status")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_else(|| "pending".to_string());
            if !VALID_STATUSES.contains(&status.as_str()) {
                return Err(format!(
                    "todo item '{id}' has invalid status '{status}' (expected one of {VALID_STATUSES:?})"
                ));
            }
            let parent = item
                .get("parent")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let capped_content: String = content.chars().take(MAX_TODO_CONTENT_CHARS).collect();
            parsed.push(TodoItem {
                id,
                content: capped_content,
                status,
                parent,
            });
        }

        let mut map = self.sessions.lock();
        let state = map.entry(session_id.to_string()).or_default();
        let before = state.items.clone();

        if merge {
            for incoming in parsed {
                if let Some(existing) = state.items.iter_mut().find(|i| i.id == incoming.id) {
                    if !incoming.content.is_empty() {
                        existing.content = incoming.content;
                    }
                    existing.status = incoming.status;
                    if incoming.parent.is_some() {
                        existing.parent = incoming.parent;
                    }
                } else if !incoming.content.is_empty() {
                    state.items.push(incoming);
                }
            }
        } else {
            state.items = parsed;
        }

        state.items.truncate(MAX_TODO_ITEMS);
        if state.items != before {
            state.revision += 1;
        }
        Ok(state.clone())
    }
}

/// `todo_list` tool: read or update the session's structured checklist.
pub struct TodoListTool {
    store: Arc<TodoStore>,
}

impl TodoListTool {
    pub fn new(store: Arc<TodoStore>) -> Self {
        Self { store }
    }
}

#[async_trait]
impl Tool for TodoListTool {
    fn name(&self) -> &str {
        "todo_list"
    }

    fn toolset(&self) -> &str {
        "todo"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "todo_list".to_string(),
            description: "Read or update your per-session task checklist. Omit `todos` to read; pass `todos` to replace (or merge=true to patch by id).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "todos": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string" },
                                "content": { "type": "string" },
                                "status": { "type": "string", "enum": ["pending", "in_progress", "completed", "cancelled"] },
                                "parent": { "type": "string" }
                            }
                        }
                    },
                    "merge": { "type": "boolean", "description": "Merge updates by id instead of replacing the entire list" }
                }
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolResult> {
        let merge = args.get("merge").and_then(Value::as_bool).unwrap_or(false);
        let state = if let Some(arr) = args.get("todos").and_then(Value::as_array) {
            match self.store.write(&ctx.session_id, arr, merge) {
                Ok(s) => s,
                Err(e) => return Ok(ToolResult::error(e)),
            }
        } else {
            self.store.snapshot(&ctx.session_id)
        };
        Ok(ToolResult::text(
            json!({
                "todos": state.items,
                "revision": state.revision,
            })
            .to_string(),
        ))
    }
}
