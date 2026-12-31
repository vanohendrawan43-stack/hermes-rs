//! Headless-safe Kanban Board persistence 100% compatible with `<profile_home>/kanban.json`
//! and `hermes-tools::builtin::kanban::KanbanStore`.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::Utc;
use hermes_memory::fs_utils::atomic_write_text;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const KANBAN_COLUMNS: &[(&str, &str)] = &[
    ("todo", "To Do"),
    ("in_progress", "In Progress"),
    ("review", "Review"),
    ("blocked", "Blocked"),
    ("done", "Done"),
];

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
pub struct KanbanDb {
    pub tasks: BTreeMap<String, KanbanTask>,
}

pub fn load_kanban(profile_dir: &Path) -> KanbanDb {
    let path = profile_dir.join("kanban.json");
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_kanban(profile_dir: &Path, db: &KanbanDb) -> Result<(), String> {
    let path = profile_dir.join("kanban.json");
    let payload = serde_json::to_string_pretty(db).map_err(|e| e.to_string())?;
    atomic_write_text(&path, &payload, ".kanban.").map_err(|e| e.to_string())
}

pub fn list_tasks_sorted(profile_dir: &Path) -> Vec<KanbanTask> {
    let mut tasks: Vec<KanbanTask> = load_kanban(profile_dir).tasks.into_values().collect();
    tasks.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    tasks
}

pub fn create_task(
    profile_dir: &Path,
    title: &str,
    description: &str,
    status: &str,
    priority: &str,
    labels: Vec<String>,
) -> Result<KanbanTask, String> {
    let clean_title = title.trim();
    if clean_title.is_empty() {
        return Err("task title cannot be empty".to_string());
    }
    let now = Utc::now().to_rfc3339();
    let id = format!("kb_{}", &Uuid::new_v4().simple().to_string()[..8]);
    let task = KanbanTask {
        id: id.clone(),
        title: clean_title.to_string(),
        description: description.to_string(),
        status: status.to_string(),
        priority: priority.to_string(),
        labels,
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
    let mut db = load_kanban(profile_dir);
    db.tasks.insert(id, task.clone());
    save_kanban(profile_dir, &db)?;
    Ok(task)
}

pub fn update_task(
    profile_dir: &Path,
    id: &str,
    title: Option<&str>,
    description: Option<&str>,
    status: Option<&str>,
    priority: Option<&str>,
    labels: Option<Vec<String>>,
) -> Result<KanbanTask, String> {
    let mut db = load_kanban(profile_dir);
    let Some(task) = db.tasks.get_mut(id) else {
        return Err(format!("task '{id}' not found"));
    };
    if let Some(t) = title
        && !t.trim().is_empty()
    {
        task.title = t.trim().to_string();
    }
    if let Some(d) = description {
        task.description = d.to_string();
    }
    if let Some(s) = status {
        task.status = s.to_string();
    }
    if let Some(p) = priority {
        task.priority = p.to_string();
    }
    if let Some(l) = labels {
        task.labels = l;
    }
    task.updated_at = Utc::now().to_rfc3339();
    let updated = task.clone();
    save_kanban(profile_dir, &db)?;
    Ok(updated)
}

pub fn add_comment(
    profile_dir: &Path,
    id: &str,
    author: &str,
    body: &str,
) -> Result<KanbanTask, String> {
    let clean = body.trim();
    if clean.is_empty() {
        return Err("comment cannot be empty".to_string());
    }
    let mut db = load_kanban(profile_dir);
    let Some(task) = db.tasks.get_mut(id) else {
        return Err(format!("task '{id}' not found"));
    };
    let now = Utc::now().to_rfc3339();
    task.comments.push(KanbanComment {
        id: format!("cm_{}", &Uuid::new_v4().simple().to_string()[..8]),
        author: author.to_string(),
        body: clean.to_string(),
        created_at: now.clone(),
    });
    task.updated_at = now;
    let updated = task.clone();
    save_kanban(profile_dir, &db)?;
    Ok(updated)
}

pub fn delete_task(profile_dir: &Path, id: &str) -> Result<bool, String> {
    let mut db = load_kanban(profile_dir);
    let removed = db.tasks.remove(id).is_some();
    if removed {
        save_kanban(profile_dir, &db)?;
    }
    Ok(removed)
}
