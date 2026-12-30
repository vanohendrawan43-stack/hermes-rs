//! Wave 10 Dashboard Workspace handlers:
//! 1. Visual Kanban Board APIs reading/writing `<profile_home>/kanban.json` with 100% schema
//!    compatibility with `hermes-tools::builtin::kanban::KanbanStore` (15 built-in `kanban_*` tools).
//! 2. Sandboxed Workspace Files Explorer (`GET /files`, `/files/read`, `PUT /files/write`,
//!    `GET /files/download`) with fail-closed canonical path containment and sensitive-file blocking.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, Utc};
use hermes_memory::fs_utils::atomic_write_text;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{DashboardHttpResponse, DashboardState};

pub const MAX_READ_TEXT_BYTES: usize = 512 * 1024;
pub const MAX_WRITE_TEXT_BYTES: usize = 2 * 1024 * 1024;
pub const VALID_KANBAN_STATUSES: &[&str] = &["todo", "in_progress", "review", "blocked", "done"];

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

fn load_kanban_db(path: &Path) -> KanbanDb {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_kanban_db(path: &Path, db: &KanbanDb) -> Result<(), String> {
    let payload = serde_json::to_string_pretty(db).map_err(|e| e.to_string())?;
    atomic_write_text(path, &payload, ".kanban.").map_err(|e| e.to_string())
}

fn normalize_kanban_status(raw: &str) -> Result<String, String> {
    let s = raw.trim().to_ascii_lowercase();
    if VALID_KANBAN_STATUSES.contains(&s.as_str()) {
        Ok(s)
    } else {
        Err(format!(
            "invalid kanban status '{raw}': expected one of {}",
            VALID_KANBAN_STATUSES.join(", ")
        ))
    }
}

fn normalize_kanban_priority(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "high" | "urgent" | "p0" | "p1" => "high".to_string(),
        "low" | "p3" => "low".to_string(),
        _ => "medium".to_string(),
    }
}

pub fn handle_kanban_get(
    state: &DashboardState,
    profile_param: Option<&str>,
) -> DashboardHttpResponse {
    let (prof_name, prof_dir) = match state.resolve_profile_dir(profile_param) {
        Ok(v) => v,
        Err(e) => return DashboardHttpResponse::json(400, &json!({ "error": e })),
    };
    let db = load_kanban_db(&prof_dir.join("kanban.json"));
    let mut tasks: Vec<KanbanTask> = db.tasks.into_values().collect();
    tasks.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for s in VALID_KANBAN_STATUSES {
        counts.insert(s, 0);
    }
    for t in &tasks {
        if let Some(c) = counts.get_mut(t.status.as_str()) {
            *c += 1;
        }
    }

    DashboardHttpResponse::json(
        200,
        &json!({
            "profile": prof_name,
            "counts": {
                "todo": counts["todo"],
                "in_progress": counts["in_progress"],
                "review": counts["review"],
                "blocked": counts["blocked"],
                "done": counts["done"],
                "total": tasks.len(),
            },
            "tasks": tasks,
        }),
    )
}

pub fn handle_kanban_post(
    state: &DashboardState,
    profile_param: Option<&str>,
    body: &[u8],
) -> DashboardHttpResponse {
    let Ok(val) = serde_json::from_slice::<Value>(body) else {
        return DashboardHttpResponse::json(400, &json!({ "error": "invalid JSON" }));
    };
    let effective_prof = val.get("profile").and_then(Value::as_str).or(profile_param);
    let (prof_name, prof_dir) = match state.resolve_profile_dir(effective_prof) {
        Ok(v) => v,
        Err(e) => return DashboardHttpResponse::json(400, &json!({ "error": e })),
    };
    let Some(title) = val
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return DashboardHttpResponse::json(400, &json!({ "error": "missing required `title`" }));
    };
    let status = match normalize_kanban_status(
        val.get("status").and_then(Value::as_str).unwrap_or("todo"),
    ) {
        Ok(s) => s,
        Err(e) => return DashboardHttpResponse::json(400, &json!({ "error": e })),
    };
    let priority = normalize_kanban_priority(
        val.get("priority")
            .and_then(Value::as_str)
            .unwrap_or("medium"),
    );
    let labels: Vec<String> = val
        .get("labels")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let now = Utc::now().to_rfc3339();
    let id = format!("kb_{}", &Uuid::new_v4().simple().to_string()[..8]);
    let task = KanbanTask {
        id: id.clone(),
        title: title.to_string(),
        description: val
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        status,
        priority,
        labels,
        depends_on: Vec::new(),
        schedule_at: val
            .get("schedule_at")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        heartbeat_at: None,
        summary: None,
        block_reason: None,
        comments: Vec::new(),
        attachments: Vec::new(),
        created_at: now.clone(),
        updated_at: now,
    };

    let kb_path = prof_dir.join("kanban.json");
    let mut db = load_kanban_db(&kb_path);
    db.tasks.insert(id, task.clone());
    if let Err(e) = save_kanban_db(&kb_path, &db) {
        return DashboardHttpResponse::json(500, &json!({ "error": e }));
    }
    DashboardHttpResponse::json(
        201,
        &json!({ "ok": true, "profile": prof_name, "task": task }),
    )
}

pub fn handle_kanban_put(
    state: &DashboardState,
    profile_param: Option<&str>,
    body: &[u8],
) -> DashboardHttpResponse {
    let Ok(val) = serde_json::from_slice::<Value>(body) else {
        return DashboardHttpResponse::json(400, &json!({ "error": "invalid JSON" }));
    };
    let effective_prof = val.get("profile").and_then(Value::as_str).or(profile_param);
    let (prof_name, prof_dir) = match state.resolve_profile_dir(effective_prof) {
        Ok(v) => v,
        Err(e) => return DashboardHttpResponse::json(400, &json!({ "error": e })),
    };
    let Some(id) = val
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return DashboardHttpResponse::json(400, &json!({ "error": "missing required `id`" }));
    };

    let kb_path = prof_dir.join("kanban.json");
    let mut db = load_kanban_db(&kb_path);
    let Some(task) = db.tasks.get_mut(id) else {
        return DashboardHttpResponse::json(
            404,
            &json!({ "error": format!("kanban task '{id}' not found") }),
        );
    };

    if let Some(title) = val
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        task.title = title.to_string();
    }
    if let Some(desc) = val.get("description").and_then(Value::as_str) {
        task.description = desc.to_string();
    }
    if let Some(raw_status) = val.get("status").and_then(Value::as_str) {
        match normalize_kanban_status(raw_status) {
            Ok(s) => task.status = s,
            Err(e) => return DashboardHttpResponse::json(400, &json!({ "error": e })),
        }
    }
    if let Some(raw_prio) = val.get("priority").and_then(Value::as_str) {
        task.priority = normalize_kanban_priority(raw_prio);
    }
    if let Some(arr) = val.get("labels").and_then(Value::as_array) {
        task.labels = arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
    }
    if let Some(sum_val) = val.get("summary") {
        task.summary = sum_val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    if let Some(br_val) = val.get("block_reason") {
        task.block_reason = br_val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    if let Some(sc_val) = val.get("schedule_at") {
        task.schedule_at = sc_val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    task.updated_at = Utc::now().to_rfc3339();
    let updated = task.clone();

    if let Err(e) = save_kanban_db(&kb_path, &db) {
        return DashboardHttpResponse::json(500, &json!({ "error": e }));
    }
    DashboardHttpResponse::json(
        200,
        &json!({ "ok": true, "profile": prof_name, "task": updated }),
    )
}

pub fn handle_kanban_comment(
    state: &DashboardState,
    profile_param: Option<&str>,
    body: &[u8],
) -> DashboardHttpResponse {
    let Ok(val) = serde_json::from_slice::<Value>(body) else {
        return DashboardHttpResponse::json(400, &json!({ "error": "invalid JSON" }));
    };
    let effective_prof = val.get("profile").and_then(Value::as_str).or(profile_param);
    let (prof_name, prof_dir) = match state.resolve_profile_dir(effective_prof) {
        Ok(v) => v,
        Err(e) => return DashboardHttpResponse::json(400, &json!({ "error": e })),
    };
    let Some(id) = val
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return DashboardHttpResponse::json(400, &json!({ "error": "missing required `id`" }));
    };
    let Some(comment_body) = val
        .get("body")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return DashboardHttpResponse::json(400, &json!({ "error": "missing required `body`" }));
    };
    let author = val
        .get("author")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("dashboard")
        .to_string();

    let kb_path = prof_dir.join("kanban.json");
    let mut db = load_kanban_db(&kb_path);
    let Some(task) = db.tasks.get_mut(id) else {
        return DashboardHttpResponse::json(
            404,
            &json!({ "error": format!("kanban task '{id}' not found") }),
        );
    };

    let now = Utc::now().to_rfc3339();
    let comment = KanbanComment {
        id: format!("cm_{}", &Uuid::new_v4().simple().to_string()[..8]),
        author,
        body: comment_body.to_string(),
        created_at: now.clone(),
    };
    task.comments.push(comment.clone());
    task.updated_at = now;
    let updated = task.clone();

    if let Err(e) = save_kanban_db(&kb_path, &db) {
        return DashboardHttpResponse::json(500, &json!({ "error": e }));
    }
    DashboardHttpResponse::json(
        201,
        &json!({ "ok": true, "profile": prof_name, "comment": comment, "task": updated }),
    )
}

pub fn handle_kanban_delete(
    state: &DashboardState,
    profile_param: Option<&str>,
    query: &BTreeMap<String, String>,
    body: &[u8],
) -> DashboardHttpResponse {
    let val = serde_json::from_slice::<Value>(body).unwrap_or_else(|_| json!({}));
    let effective_prof = val.get("profile").and_then(Value::as_str).or(profile_param);
    let (prof_name, prof_dir) = match state.resolve_profile_dir(effective_prof) {
        Ok(v) => v,
        Err(e) => return DashboardHttpResponse::json(400, &json!({ "error": e })),
    };
    let id = query
        .get("id")
        .map(String::as_str)
        .or_else(|| val.get("id").and_then(Value::as_str))
        .map(str::trim)
        .unwrap_or("");
    if id.is_empty() {
        return DashboardHttpResponse::json(400, &json!({ "error": "missing required `id`" }));
    }
    let kb_path = prof_dir.join("kanban.json");
    let mut db = load_kanban_db(&kb_path);
    let deleted = db.tasks.remove(id).is_some();
    if deleted && let Err(e) = save_kanban_db(&kb_path, &db) {
        return DashboardHttpResponse::json(500, &json!({ "error": e }));
    }
    DashboardHttpResponse::json(
        200,
        &json!({ "ok": true, "profile": prof_name, "id": id, "deleted": deleted }),
    )
}

// ============================================================================
// Sandboxed Workspace Files Explorer (Fail-Closed Containment + Secret Filter)
// ============================================================================

/// Returns `true` if any component of `rel_path` matches a blocked sensitive file or directory.
pub fn is_sensitive_workspace_path(rel_path: &str) -> bool {
    let norm = rel_path.replace('\\', "/");
    for seg in norm.split('/').filter(|s| !s.is_empty()) {
        let lower = seg.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            ".git"
                | ".env"
                | "credentials.json"
                | "credentials.env"
                | "token.json"
                | "auth.json"
                | ".vault_key"
                | "browser_vault.json"
                | "id_rsa"
                | "id_ed25519"
        ) || lower.starts_with(".env.")
            || lower.ends_with(".key")
            || lower.ends_with(".pem")
            || lower.ends_with(".p12")
            || lower.ends_with(".pfx")
        {
            return true;
        }
    }
    false
}

/// Fail-closed canonical path resolution inside `workspace_root`.
fn resolve_sandboxed_path(
    workspace_root: &Path,
    raw_rel: &str,
    must_exist: bool,
) -> Result<(PathBuf, String), (u16, String)> {
    let trimmed = raw_rel.trim();
    if trimmed.contains('\0') {
        return Err((403, "forbidden null byte in path".to_string()));
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err((403, "absolute paths are forbidden".to_string()));
    }
    // Reject Windows drive-letter prefixes like `C:...`
    if trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':' {
        return Err((403, "drive-qualified paths are forbidden".to_string()));
    }

    let mut clean_parts: Vec<String> = Vec::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(s) => {
                let seg = s.to_string_lossy().to_string();
                if seg == ".." {
                    return Err((403, "path traversal ('..') is forbidden".to_string()));
                }
                clean_parts.push(seg);
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err((403, "path traversal is forbidden".to_string()));
            }
        }
    }

    let rel_norm = clean_parts.join("/");
    if !rel_norm.is_empty() && is_sensitive_workspace_path(&rel_norm) {
        return Err((
            403,
            format!("access to sensitive path '{rel_norm}' is blocked"),
        ));
    }

    let canon_root = std::fs::canonicalize(workspace_root)
        .map_err(|e| (500, format!("workspace root unavailable: {e}")))?;

    let candidate = if clean_parts.is_empty() {
        canon_root.clone()
    } else {
        clean_parts
            .iter()
            .fold(canon_root.clone(), |acc, p| acc.join(p))
    };

    if must_exist {
        if !candidate.exists() {
            return Err((404, format!("path '{rel_norm}' not found")));
        }
        let canon_target = std::fs::canonicalize(&candidate)
            .map_err(|e| (403, format!("failed to resolve path: {e}")))?;
        if !canon_target.starts_with(&canon_root) {
            return Err((
                403,
                "symlink escape outside workspace is forbidden".to_string(),
            ));
        }
        Ok((canon_target, rel_norm))
    } else {
        // Walk up to the deepest existing ancestor and verify it stays inside `canon_root`.
        let mut ancestor = candidate.as_path();
        while !ancestor.exists() {
            let Some(parent) = ancestor.parent() else {
                return Err((403, "invalid target path".to_string()));
            };
            ancestor = parent;
        }
        let canon_ancestor = std::fs::canonicalize(ancestor)
            .map_err(|e| (403, format!("failed to resolve parent path: {e}")))?;
        if !canon_ancestor.starts_with(&canon_root) {
            return Err((403, "target escapes workspace root".to_string()));
        }
        Ok((candidate, rel_norm))
    }
}

fn is_binary_extension(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "db" | "sqlite"
            | "sqlite3"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "ico"
            | "pdf"
            | "zip"
            | "gz"
            | "tar"
            | "7z"
            | "exe"
            | "dll"
            | "so"
            | "dylib"
            | "wasm"
            | "mp3"
            | "ogg"
            | "wav"
            | "mp4"
            | "xlsx"
            | "docx"
            | "pptx"
    )
}

fn is_writable_text_extension(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "md" | "txt"
            | "csv"
            | "json"
            | "yaml"
            | "yml"
            | "toml"
            | "log"
            | "py"
            | "rs"
            | "js"
            | "ts"
            | "html"
            | "css"
            | "sql"
            | "sh"
            | "ps1"
    )
}

fn content_type_for_ext(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        "md" => "text/markdown; charset=utf-8",
        "txt" | "log" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "yaml" | "yml" => "text/yaml; charset=utf-8",
        "html" => "text/html; charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "pdf" => "application/pdf",
        "gz" => "application/gzip",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

pub fn handle_files_list(
    state: &DashboardState,
    query: &BTreeMap<String, String>,
) -> DashboardHttpResponse {
    let raw_path = query.get("path").map(String::as_str).unwrap_or("");
    let (dir_path, rel_norm) = match resolve_sandboxed_path(&state.workspace_dir, raw_path, true) {
        Ok(v) => v,
        Err((code, msg)) => return DashboardHttpResponse::json(code, &json!({ "error": msg })),
    };
    if !dir_path.is_dir() {
        return DashboardHttpResponse::json(
            400,
            &json!({ "error": format!("'{rel_norm}' is not a directory") }),
        );
    }

    let Ok(rd) = std::fs::read_dir(&dir_path) else {
        return DashboardHttpResponse::json(500, &json!({ "error": "failed to read directory" }));
    };
    let canon_root =
        std::fs::canonicalize(&state.workspace_dir).unwrap_or_else(|_| state.workspace_dir.clone());
    let mut entries: Vec<Value> = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let item_rel = if rel_norm.is_empty() {
            name.clone()
        } else {
            format!("{rel_norm}/{name}")
        };
        if is_sensitive_workspace_path(&item_rel) {
            continue;
        }
        let p = entry.path();
        // Skip symlinks pointing outside workspace root
        if let Ok(canon) = std::fs::canonicalize(&p)
            && !canon.starts_with(&canon_root)
        {
            continue;
        }
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let is_dir = meta.is_dir();
        let size_bytes = if is_dir { 0 } else { meta.len() };
        let modified_at = meta
            .modified()
            .ok()
            .map(|t| DateTime::<Utc>::from(t).to_rfc3339())
            .unwrap_or_default();
        let ext = if is_dir {
            String::new()
        } else {
            p.extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default()
        };
        entries.push(json!({
            "name": name,
            "path": item_rel,
            "is_dir": is_dir,
            "size_bytes": size_bytes,
            "modified_at": modified_at,
            "ext": ext,
        }));
    }

    entries.sort_by(|a, b| {
        let ad = a["is_dir"].as_bool().unwrap_or(false);
        let bd = b["is_dir"].as_bool().unwrap_or(false);
        bd.cmp(&ad).then_with(|| {
            let an = a["name"].as_str().unwrap_or("").to_ascii_lowercase();
            let bn = b["name"].as_str().unwrap_or("").to_ascii_lowercase();
            an.cmp(&bn)
        })
    });

    DashboardHttpResponse::json(
        200,
        &json!({
            "workspace_root": state.workspace_dir.display().to_string(),
            "path": rel_norm,
            "entries": entries,
        }),
    )
}

pub fn handle_files_read(
    state: &DashboardState,
    query: &BTreeMap<String, String>,
) -> DashboardHttpResponse {
    let raw_path = query.get("path").map(String::as_str).unwrap_or("");
    if raw_path.trim().is_empty() {
        return DashboardHttpResponse::json(400, &json!({ "error": "missing `path` query param" }));
    }
    let (file_path, rel_norm) = match resolve_sandboxed_path(&state.workspace_dir, raw_path, true) {
        Ok(v) => v,
        Err((code, msg)) => return DashboardHttpResponse::json(code, &json!({ "error": msg })),
    };
    if !file_path.is_file() {
        return DashboardHttpResponse::json(
            400,
            &json!({ "error": format!("'{rel_norm}' is not a regular file") }),
        );
    }
    let meta = match std::fs::metadata(&file_path) {
        Ok(m) => m,
        Err(e) => return DashboardHttpResponse::json(500, &json!({ "error": e.to_string() })),
    };
    let size_bytes = meta.len();
    let name = file_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let ext = file_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if is_binary_extension(&ext) || size_bytes as usize > MAX_READ_TEXT_BYTES {
        return DashboardHttpResponse::json(
            200,
            &json!({
                "path": rel_norm,
                "name": name,
                "ext": ext,
                "size_bytes": size_bytes,
                "is_binary": true,
                "content": Value::Null,
            }),
        );
    }

    let bytes = match std::fs::read(&file_path) {
        Ok(b) => b,
        Err(e) => return DashboardHttpResponse::json(500, &json!({ "error": e.to_string() })),
    };
    if bytes.contains(&0) {
        return DashboardHttpResponse::json(
            200,
            &json!({
                "path": rel_norm,
                "name": name,
                "ext": ext,
                "size_bytes": size_bytes,
                "is_binary": true,
                "content": Value::Null,
            }),
        );
    }
    match String::from_utf8(bytes) {
        Ok(text) => DashboardHttpResponse::json(
            200,
            &json!({
                "path": rel_norm,
                "name": name,
                "ext": ext,
                "size_bytes": size_bytes,
                "is_binary": false,
                "content": text,
            }),
        ),
        Err(_) => DashboardHttpResponse::json(
            200,
            &json!({
                "path": rel_norm,
                "name": name,
                "ext": ext,
                "size_bytes": size_bytes,
                "is_binary": true,
                "content": Value::Null,
            }),
        ),
    }
}

pub fn handle_files_write(state: &DashboardState, body: &[u8]) -> DashboardHttpResponse {
    let Ok(val) = serde_json::from_slice::<Value>(body) else {
        return DashboardHttpResponse::json(400, &json!({ "error": "invalid JSON" }));
    };
    let raw_path = val.get("path").and_then(Value::as_str).unwrap_or("");
    if raw_path.trim().is_empty() {
        return DashboardHttpResponse::json(400, &json!({ "error": "missing required `path`" }));
    }
    let content = val.get("content").and_then(Value::as_str).unwrap_or("");
    if content.len() > MAX_WRITE_TEXT_BYTES {
        return DashboardHttpResponse::json(
            413,
            &json!({ "error": "file content exceeds 2 MiB limit" }),
        );
    }

    let (target_path, rel_norm) =
        match resolve_sandboxed_path(&state.workspace_dir, raw_path, false) {
            Ok(v) => v,
            Err((code, msg)) => return DashboardHttpResponse::json(code, &json!({ "error": msg })),
        };
    let ext = target_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    if !is_writable_text_extension(ext) {
        return DashboardHttpResponse::json(
            400,
            &json!({ "error": format!("file extension '.{ext}' is not allowed for web editor writes") }),
        );
    }

    if let Err(e) = atomic_write_text(&target_path, content, ".wsfile.") {
        return DashboardHttpResponse::json(
            500,
            &json!({ "error": format!("failed to write file: {e}") }),
        );
    }
    DashboardHttpResponse::json(
        200,
        &json!({
            "ok": true,
            "path": rel_norm,
            "size_bytes": content.len(),
        }),
    )
}

pub fn handle_files_download(
    state: &DashboardState,
    query: &BTreeMap<String, String>,
) -> DashboardHttpResponse {
    let raw_path = query.get("path").map(String::as_str).unwrap_or("");
    if raw_path.trim().is_empty() {
        return DashboardHttpResponse::json(400, &json!({ "error": "missing `path` query param" }));
    }
    let (file_path, rel_norm) = match resolve_sandboxed_path(&state.workspace_dir, raw_path, true) {
        Ok(v) => v,
        Err((code, msg)) => return DashboardHttpResponse::json(code, &json!({ "error": msg })),
    };
    if !file_path.is_file() {
        return DashboardHttpResponse::json(
            400,
            &json!({ "error": format!("'{rel_norm}' is not a file") }),
        );
    }
    let bytes = match std::fs::read(&file_path) {
        Ok(b) => b,
        Err(e) => return DashboardHttpResponse::json(500, &json!({ "error": e.to_string() })),
    };
    let fname: String = file_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("download.bin")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let ext = file_path.extension().and_then(|e| e.to_str()).unwrap_or("");
    DashboardHttpResponse {
        status: 200,
        content_type: content_type_for_ext(ext),
        extra_headers: vec![(
            "Content-Disposition".to_string(),
            format!("attachment; filename=\"{fname}\""),
        )],
        body: bytes,
    }
}
