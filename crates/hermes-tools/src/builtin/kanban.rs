//! Complete `kanban` toolset (all 15 tools) with persistent JSON-backed `KanbanStore`
//! mirrored 1:1 from `./reference/hermes-agent/tools/kanban_tools.py`:
//! `kanban_show`, `kanban_list`, `kanban_create`, `kanban_complete`, `kanban_block`,
//! `kanban_unblock`, `kanban_request_review`, `kanban_request_changes`, `kanban_heartbeat`,
//! `kanban_comment`, `kanban_link`, `kanban_attach`, `kanban_attach_url`, `kanban_attachments`,
//! `kanban_schedule`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use hermes_types::Result;
use hermes_types::traits::{Tool, ToolContext};
use hermes_types::wire::{ToolDefinition, ToolResult};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KanbanAttachment {
    pub id: String,
    pub kind: String,
    pub path_or_url: String,
    pub label: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KanbanComment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KanbanTask {
    pub id: String,
    pub title: String,
    pub description: String,
    pub status: String,
    pub priority: String,
    pub labels: Vec<String>,
    pub depends_on: Vec<String>,
    pub schedule_at: Option<String>,
    pub heartbeat_at: Option<String>,
    pub summary: Option<String>,
    pub block_reason: Option<String>,
    pub comments: Vec<KanbanComment>,
    pub attachments: Vec<KanbanAttachment>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct KanbanDb {
    tasks: BTreeMap<String, KanbanTask>,
}

/// Persistent JSON-backed kanban board store.
pub struct KanbanStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl KanbanStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    fn load(&self) -> KanbanDb {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn save(&self, db: &KanbanDb) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(
            &self.path,
            serde_json::to_string_pretty(db).unwrap_or_default(),
        )
    }
}

/// Generic tool adapter for each of the 15 kanban tools.
pub struct KanbanTool {
    name: &'static str,
    description: &'static str,
    parameters: Value,
    parallel_safe: bool,
    store: Arc<KanbanStore>,
}

impl KanbanTool {
    fn new(
        name: &'static str,
        description: &'static str,
        parameters: Value,
        parallel_safe: bool,
        store: Arc<KanbanStore>,
    ) -> Self {
        Self {
            name,
            description,
            parameters,
            parallel_safe,
            store,
        }
    }
}

#[async_trait]
impl Tool for KanbanTool {
    fn name(&self) -> &str {
        self.name
    }

    fn toolset(&self) -> &str {
        "kanban"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name.to_string(),
            description: self.description.to_string(),
            parameters: self.parameters.clone(),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        self.parallel_safe
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolResult> {
        let _guard = self.store.lock.lock();
        let mut db = self.store.load();
        let now = Utc::now().to_rfc3339();

        let task_id_arg = || {
            args.get("task_id")
                .or_else(|| args.get("id"))
                .and_then(Value::as_str)
                .map(str::to_string)
        };

        match self.name {
            "kanban_create" => {
                let Some(title) = args
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return Ok(ToolResult::error("missing required parameter `title`"));
                };
                let id = args
                    .get("task_id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("kb_{}", &Uuid::new_v4().simple().to_string()[..8]));
                let task = KanbanTask {
                    id: id.clone(),
                    title: title.to_string(),
                    description: args
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    status: args
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("todo")
                        .to_string(),
                    priority: args
                        .get("priority")
                        .and_then(Value::as_str)
                        .unwrap_or("medium")
                        .to_string(),
                    labels: args
                        .get("labels")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                    depends_on: Vec::new(),
                    schedule_at: None,
                    heartbeat_at: None,
                    summary: None,
                    block_reason: None,
                    comments: Vec::new(),
                    attachments: Vec::new(),
                    created_at: now.clone(),
                    updated_at: now,
                };
                db.tasks.insert(id, task.clone());
                self.store.save(&db)?;
                Ok(ToolResult::text(
                    json!({ "status": "created", "task": task }).to_string(),
                ))
            }
            "kanban_list" => {
                let status_filter = args.get("status").and_then(Value::as_str);
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
                let tasks: Vec<&KanbanTask> = db
                    .tasks
                    .values()
                    .filter(|t| status_filter.is_none_or(|s| t.status == s))
                    .take(limit)
                    .collect();
                Ok(ToolResult::text(
                    json!({ "count": tasks.len(), "tasks": tasks }).to_string(),
                ))
            }
            "kanban_show" => {
                let Some(id) = task_id_arg() else {
                    return Ok(ToolResult::error("missing required parameter `task_id`"));
                };
                match db.tasks.get(&id) {
                    Some(task) => Ok(ToolResult::text(serde_json::to_string(task)?)),
                    None => Ok(ToolResult::error(format!("kanban task '{id}' not found"))),
                }
            }
            "kanban_complete" => {
                let Some(id) = task_id_arg() else {
                    return Ok(ToolResult::error("missing required parameter `task_id`"));
                };
                let Some(task) = db.tasks.get_mut(&id) else {
                    return Ok(ToolResult::error(format!("kanban task '{id}' not found")));
                };
                task.status = "done".to_string();
                task.summary = args
                    .get("summary")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                task.updated_at = now;
                let snap = task.clone();
                self.store.save(&db)?;
                Ok(ToolResult::text(
                    json!({ "status": "done", "task": snap }).to_string(),
                ))
            }
            "kanban_block" => {
                let Some(id) = task_id_arg() else {
                    return Ok(ToolResult::error("missing required parameter `task_id`"));
                };
                let Some(task) = db.tasks.get_mut(&id) else {
                    return Ok(ToolResult::error(format!("kanban task '{id}' not found")));
                };
                task.status = "blocked".to_string();
                task.block_reason = args
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                task.updated_at = now;
                let snap = task.clone();
                self.store.save(&db)?;
                Ok(ToolResult::text(
                    json!({ "status": "blocked", "task": snap }).to_string(),
                ))
            }
            "kanban_unblock" => {
                let Some(id) = task_id_arg() else {
                    return Ok(ToolResult::error("missing required parameter `task_id`"));
                };
                let Some(task) = db.tasks.get_mut(&id) else {
                    return Ok(ToolResult::error(format!("kanban task '{id}' not found")));
                };
                task.status = "in_progress".to_string();
                task.block_reason = None;
                task.updated_at = now;
                let snap = task.clone();
                self.store.save(&db)?;
                Ok(ToolResult::text(
                    json!({ "status": "unblocked", "task": snap }).to_string(),
                ))
            }
            "kanban_request_review" => {
                let Some(id) = task_id_arg() else {
                    return Ok(ToolResult::error("missing required parameter `task_id`"));
                };
                let Some(task) = db.tasks.get_mut(&id) else {
                    return Ok(ToolResult::error(format!("kanban task '{id}' not found")));
                };
                task.status = "in_review".to_string();
                task.summary = args
                    .get("summary")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                task.updated_at = now;
                let snap = task.clone();
                self.store.save(&db)?;
                Ok(ToolResult::text(
                    json!({ "status": "in_review", "task": snap }).to_string(),
                ))
            }
            "kanban_request_changes" => {
                let Some(id) = task_id_arg() else {
                    return Ok(ToolResult::error("missing required parameter `task_id`"));
                };
                let Some(task) = db.tasks.get_mut(&id) else {
                    return Ok(ToolResult::error(format!("kanban task '{id}' not found")));
                };
                task.status = "changes_requested".to_string();
                if let Some(feedback) = args.get("feedback").and_then(Value::as_str) {
                    task.comments.push(KanbanComment {
                        id: format!("c_{}", &Uuid::new_v4().simple().to_string()[..8]),
                        author: ctx.session_id.clone(),
                        body: feedback.to_string(),
                        created_at: now.clone(),
                    });
                }
                task.updated_at = now;
                let snap = task.clone();
                self.store.save(&db)?;
                Ok(ToolResult::text(
                    json!({ "status": "changes_requested", "task": snap }).to_string(),
                ))
            }
            "kanban_heartbeat" => {
                let Some(id) = task_id_arg() else {
                    return Ok(ToolResult::error("missing required parameter `task_id`"));
                };
                let Some(task) = db.tasks.get_mut(&id) else {
                    return Ok(ToolResult::error(format!("kanban task '{id}' not found")));
                };
                task.heartbeat_at = Some(now.clone());
                task.updated_at = now;
                let hb = task.heartbeat_at.clone();
                self.store.save(&db)?;
                Ok(ToolResult::text(
                    json!({ "status": "ok", "task_id": id, "heartbeat_at": hb }).to_string(),
                ))
            }
            "kanban_comment" => {
                let Some(id) = task_id_arg() else {
                    return Ok(ToolResult::error("missing required parameter `task_id`"));
                };
                let Some(body) = args
                    .get("body")
                    .or_else(|| args.get("comment"))
                    .and_then(Value::as_str)
                else {
                    return Ok(ToolResult::error("missing required parameter `body`"));
                };
                let Some(task) = db.tasks.get_mut(&id) else {
                    return Ok(ToolResult::error(format!("kanban task '{id}' not found")));
                };
                let comment = KanbanComment {
                    id: format!("c_{}", &Uuid::new_v4().simple().to_string()[..8]),
                    author: ctx.session_id.clone(),
                    body: body.to_string(),
                    created_at: now.clone(),
                };
                task.comments.push(comment.clone());
                task.updated_at = now;
                self.store.save(&db)?;
                Ok(ToolResult::text(
                    json!({ "status": "commented", "comment": comment }).to_string(),
                ))
            }
            "kanban_link" => {
                let Some(id) = task_id_arg() else {
                    return Ok(ToolResult::error("missing required parameter `task_id`"));
                };
                let Some(dep) = args
                    .get("depends_on")
                    .or_else(|| args.get("target_task_id"))
                    .and_then(Value::as_str)
                else {
                    return Ok(ToolResult::error("missing required parameter `depends_on`"));
                };
                let Some(task) = db.tasks.get_mut(&id) else {
                    return Ok(ToolResult::error(format!("kanban task '{id}' not found")));
                };
                if !task.depends_on.iter().any(|d| d == dep) {
                    task.depends_on.push(dep.to_string());
                }
                task.updated_at = now;
                let deps = task.depends_on.clone();
                self.store.save(&db)?;
                Ok(ToolResult::text(
                    json!({ "status": "linked", "task_id": id, "depends_on": deps }).to_string(),
                ))
            }
            "kanban_attach" => {
                let Some(id) = task_id_arg() else {
                    return Ok(ToolResult::error("missing required parameter `task_id`"));
                };
                let Some(path) = args.get("path").and_then(Value::as_str) else {
                    return Ok(ToolResult::error("missing required parameter `path`"));
                };
                let Some(task) = db.tasks.get_mut(&id) else {
                    return Ok(ToolResult::error(format!("kanban task '{id}' not found")));
                };
                let att = KanbanAttachment {
                    id: format!("a_{}", &Uuid::new_v4().simple().to_string()[..8]),
                    kind: "file".to_string(),
                    path_or_url: path.to_string(),
                    label: args
                        .get("label")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    created_at: now.clone(),
                };
                task.attachments.push(att.clone());
                task.updated_at = now;
                self.store.save(&db)?;
                Ok(ToolResult::text(
                    json!({ "status": "attached", "attachment": att }).to_string(),
                ))
            }
            "kanban_attach_url" => {
                let Some(id) = task_id_arg() else {
                    return Ok(ToolResult::error("missing required parameter `task_id`"));
                };
                let Some(url) = args.get("url").and_then(Value::as_str) else {
                    return Ok(ToolResult::error("missing required parameter `url`"));
                };
                let Some(task) = db.tasks.get_mut(&id) else {
                    return Ok(ToolResult::error(format!("kanban task '{id}' not found")));
                };
                let att = KanbanAttachment {
                    id: format!("a_{}", &Uuid::new_v4().simple().to_string()[..8]),
                    kind: "url".to_string(),
                    path_or_url: url.to_string(),
                    label: args
                        .get("label")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    created_at: now.clone(),
                };
                task.attachments.push(att.clone());
                task.updated_at = now;
                self.store.save(&db)?;
                Ok(ToolResult::text(
                    json!({ "status": "attached", "attachment": att }).to_string(),
                ))
            }
            "kanban_attachments" => {
                let Some(id) = task_id_arg() else {
                    return Ok(ToolResult::error("missing required parameter `task_id`"));
                };
                let Some(task) = db.tasks.get(&id) else {
                    return Ok(ToolResult::error(format!("kanban task '{id}' not found")));
                };
                Ok(ToolResult::text(
                    json!({ "task_id": id, "attachments": task.attachments }).to_string(),
                ))
            }
            "kanban_schedule" => {
                let Some(id) = task_id_arg() else {
                    return Ok(ToolResult::error("missing required parameter `task_id`"));
                };
                let Some(when) = args
                    .get("schedule_at")
                    .or_else(|| args.get("when"))
                    .and_then(Value::as_str)
                else {
                    return Ok(ToolResult::error(
                        "missing required parameter `schedule_at`",
                    ));
                };
                let Some(task) = db.tasks.get_mut(&id) else {
                    return Ok(ToolResult::error(format!("kanban task '{id}' not found")));
                };
                task.schedule_at = Some(when.to_string());
                task.updated_at = now;
                self.store.save(&db)?;
                Ok(ToolResult::text(
                    json!({ "status": "scheduled", "task_id": id, "schedule_at": when })
                        .to_string(),
                ))
            }
            other => Ok(ToolResult::error(format!("unknown kanban tool '{other}'"))),
        }
    }
}

/// Construct all 15 kanban tools sharing `store`.
pub fn build_all_kanban_tools(store: Arc<KanbanStore>) -> Vec<Arc<dyn Tool>> {
    let tid_param = json!({
        "type": "object",
        "properties": { "task_id": { "type": "string" } },
        "required": ["task_id"]
    });
    vec![
        Arc::new(KanbanTool::new(
            "kanban_show",
            "Show full details of a kanban task by task_id.",
            tid_param.clone(),
            true,
            Arc::clone(&store),
        )),
        Arc::new(KanbanTool::new(
            "kanban_list",
            "List kanban tasks optionally filtered by status.",
            json!({
                "type": "object",
                "properties": {
                    "status": { "type": "string" },
                    "limit": { "type": "integer" }
                }
            }),
            true,
            Arc::clone(&store),
        )),
        Arc::new(KanbanTool::new(
            "kanban_create",
            "Create a new kanban task.",
            json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "status": { "type": "string" },
                    "priority": { "type": "string" },
                    "labels": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["title"]
            }),
            false,
            Arc::clone(&store),
        )),
        Arc::new(KanbanTool::new(
            "kanban_complete",
            "Mark a kanban task as done with an optional structured summary.",
            json!({
                "type": "object",
                "properties": { "task_id": { "type": "string" }, "summary": { "type": "string" } },
                "required": ["task_id"]
            }),
            false,
            Arc::clone(&store),
        )),
        Arc::new(KanbanTool::new(
            "kanban_block",
            "Mark a kanban task as blocked for human or dependency input.",
            json!({
                "type": "object",
                "properties": { "task_id": { "type": "string" }, "reason": { "type": "string" } },
                "required": ["task_id"]
            }),
            false,
            Arc::clone(&store),
        )),
        Arc::new(KanbanTool::new(
            "kanban_unblock",
            "Unblock a kanban task and resume it in_progress.",
            tid_param.clone(),
            false,
            Arc::clone(&store),
        )),
        Arc::new(KanbanTool::new(
            "kanban_request_review",
            "Move a kanban task into in_review status.",
            json!({
                "type": "object",
                "properties": { "task_id": { "type": "string" }, "summary": { "type": "string" } },
                "required": ["task_id"]
            }),
            false,
            Arc::clone(&store),
        )),
        Arc::new(KanbanTool::new(
            "kanban_request_changes",
            "Return a kanban task with requested changes and feedback.",
            json!({
                "type": "object",
                "properties": { "task_id": { "type": "string" }, "feedback": { "type": "string" } },
                "required": ["task_id"]
            }),
            false,
            Arc::clone(&store),
        )),
        Arc::new(KanbanTool::new(
            "kanban_heartbeat",
            "Record a liveness heartbeat on a running kanban task.",
            tid_param.clone(),
            true,
            Arc::clone(&store),
        )),
        Arc::new(KanbanTool::new(
            "kanban_comment",
            "Append a comment to a kanban task thread.",
            json!({
                "type": "object",
                "properties": { "task_id": { "type": "string" }, "body": { "type": "string" } },
                "required": ["task_id", "body"]
            }),
            false,
            Arc::clone(&store),
        )),
        Arc::new(KanbanTool::new(
            "kanban_link",
            "Link a dependency between two kanban tasks.",
            json!({
                "type": "object",
                "properties": { "task_id": { "type": "string" }, "depends_on": { "type": "string" } },
                "required": ["task_id", "depends_on"]
            }),
            false,
            Arc::clone(&store),
        )),
        Arc::new(KanbanTool::new(
            "kanban_attach",
            "Attach a local file path to a kanban task.",
            json!({
                "type": "object",
                "properties": {
                    "task_id": { "type": "string" },
                    "path": { "type": "string" },
                    "label": { "type": "string" }
                },
                "required": ["task_id", "path"]
            }),
            false,
            Arc::clone(&store),
        )),
        Arc::new(KanbanTool::new(
            "kanban_attach_url",
            "Attach a URL reference to a kanban task.",
            json!({
                "type": "object",
                "properties": {
                    "task_id": { "type": "string" },
                    "url": { "type": "string" },
                    "label": { "type": "string" }
                },
                "required": ["task_id", "url"]
            }),
            false,
            Arc::clone(&store),
        )),
        Arc::new(KanbanTool::new(
            "kanban_attachments",
            "List attachments on a kanban task.",
            tid_param,
            true,
            Arc::clone(&store),
        )),
        Arc::new(KanbanTool::new(
            "kanban_schedule",
            "Schedule a kanban task for future dispatch.",
            json!({
                "type": "object",
                "properties": { "task_id": { "type": "string" }, "schedule_at": { "type": "string" } },
                "required": ["task_id", "schedule_at"]
            }),
            false,
            store,
        )),
    ]
}
