//! Fail-closed sandboxed workspace file operations (headless-safe).
//! Reused by `views/files.rs` and verified by headless unit/integration tests.

use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, Utc};
use hermes_memory::fs_utils::atomic_write_text;
use serde::{Deserialize, Serialize};

pub const MAX_READ_TEXT_BYTES: usize = 512 * 1024;
pub const MAX_WRITE_TEXT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceEntry {
    pub name: String,
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub modified_at: String,
    pub ext: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileContentKind {
    Text(String),
    Image { abs_path: PathBuf, size_bytes: u64 },
    Binary { abs_path: PathBuf, size_bytes: u64 },
}

#[derive(Debug, Clone)]
pub struct ReadWorkspaceFile {
    pub name: String,
    pub rel_path: String,
    pub ext: String,
    pub size_bytes: u64,
    pub kind: FileContentKind,
}

/// Returns `true` if any component of `rel_path` matches a blocked sensitive file or directory.
pub fn is_sensitive_path(rel_path: &str) -> bool {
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
            || lower.starts_with("credentials.")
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

/// Fail-closed canonical path containment inside `workspace_root`.
pub fn resolve_sandboxed_path(
    workspace_root: &Path,
    raw_rel: &str,
    must_exist: bool,
) -> Result<(PathBuf, String), String> {
    let trimmed = raw_rel.trim();
    if trimmed.contains('\0') {
        return Err("forbidden null byte in path".to_string());
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err("absolute paths are forbidden".to_string());
    }
    if trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':' {
        return Err("drive-qualified paths are forbidden".to_string());
    }

    let mut parts: Vec<String> = Vec::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(s) => {
                let seg = s.to_string_lossy().to_string();
                if seg == ".." {
                    return Err("path traversal ('..') is forbidden".to_string());
                }
                parts.push(seg);
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("path traversal is forbidden".to_string());
            }
        }
    }

    let rel_norm = parts.join("/");
    if !rel_norm.is_empty() && is_sensitive_path(&rel_norm) {
        return Err(format!("access to sensitive path '{rel_norm}' is blocked"));
    }

    let canon_root = std::fs::canonicalize(workspace_root)
        .map_err(|e| format!("workspace root unavailable: {e}"))?;

    let candidate = parts
        .iter()
        .fold(canon_root.clone(), |acc, seg| acc.join(seg));

    if must_exist {
        if !candidate.exists() {
            return Err(format!("path '{rel_norm}' not found"));
        }
        let canon_target = std::fs::canonicalize(&candidate)
            .map_err(|e| format!("failed to canonicalize target: {e}"))?;
        if !canon_target.starts_with(&canon_root) {
            return Err("symlink escape outside workspace is forbidden".to_string());
        }
        Ok((canon_target, rel_norm))
    } else {
        let mut anc = candidate.as_path();
        while !anc.exists() {
            let Some(p) = anc.parent() else {
                return Err("invalid target path".to_string());
            };
            anc = p;
        }
        let canon_anc = std::fs::canonicalize(anc)
            .map_err(|e| format!("failed to canonicalize parent: {e}"))?;
        if !canon_anc.starts_with(&canon_root) {
            return Err("target escapes workspace root".to_string());
        }
        Ok((candidate, rel_norm))
    }
}

pub fn is_image_ext(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif"
    )
}

pub fn is_binary_ext(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "db" | "sqlite"
            | "sqlite3"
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
            | "mov"
            | "mkv"
            | "xlsx"
            | "docx"
            | "pptx"
    )
}

pub fn is_writable_text_ext(ext: &str) -> bool {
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

pub fn list_workspace_dir(
    workspace_root: &Path,
    rel_dir: &str,
) -> Result<(String, Vec<WorkspaceEntry>), String> {
    let (dir_path, rel_norm) = resolve_sandboxed_path(workspace_root, rel_dir, true)?;
    if !dir_path.is_dir() {
        return Err(format!("'{rel_norm}' is not a directory"));
    }
    let canon_root =
        std::fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let rd = std::fs::read_dir(&dir_path).map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let item_rel = if rel_norm.is_empty() {
            name.clone()
        } else {
            format!("{rel_norm}/{name}")
        };
        if is_sensitive_path(&item_rel) {
            continue;
        }
        let abs = entry.path();
        if let Ok(c) = std::fs::canonicalize(&abs)
            && !c.starts_with(&canon_root)
        {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let is_dir = meta.is_dir();
        let size_bytes = if is_dir { 0 } else { meta.len() };
        let modified_at = meta
            .modified()
            .ok()
            .map(|t| {
                DateTime::<Utc>::from(t)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_default();
        let ext = if is_dir {
            String::new()
        } else {
            abs.extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default()
        };
        entries.push(WorkspaceEntry {
            name,
            rel_path: item_rel,
            abs_path: abs,
            is_dir,
            size_bytes,
            modified_at,
            ext,
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        })
    });
    Ok((rel_norm, entries))
}

pub fn read_workspace_file(
    workspace_root: &Path,
    rel_file: &str,
) -> Result<ReadWorkspaceFile, String> {
    let (abs_path, rel_norm) = resolve_sandboxed_path(workspace_root, rel_file, true)?;
    if !abs_path.is_file() {
        return Err(format!("'{rel_norm}' is not a regular file"));
    }
    let meta = std::fs::metadata(&abs_path).map_err(|e| e.to_string())?;
    let size_bytes = meta.len();
    let name = abs_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let ext = abs_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if is_image_ext(&ext) {
        return Ok(ReadWorkspaceFile {
            name,
            rel_path: rel_norm,
            ext,
            size_bytes,
            kind: FileContentKind::Image {
                abs_path,
                size_bytes,
            },
        });
    }
    if is_binary_ext(&ext) || size_bytes as usize > MAX_READ_TEXT_BYTES {
        return Ok(ReadWorkspaceFile {
            name,
            rel_path: rel_norm,
            ext,
            size_bytes,
            kind: FileContentKind::Binary {
                abs_path,
                size_bytes,
            },
        });
    }
    let bytes = std::fs::read(&abs_path).map_err(|e| e.to_string())?;
    if bytes.contains(&0) {
        return Ok(ReadWorkspaceFile {
            name,
            rel_path: rel_norm,
            ext,
            size_bytes,
            kind: FileContentKind::Binary {
                abs_path,
                size_bytes,
            },
        });
    }
    match String::from_utf8(bytes) {
        Ok(text) => Ok(ReadWorkspaceFile {
            name,
            rel_path: rel_norm,
            ext,
            size_bytes,
            kind: FileContentKind::Text(text),
        }),
        Err(_) => Ok(ReadWorkspaceFile {
            name,
            rel_path: rel_norm,
            ext,
            size_bytes,
            kind: FileContentKind::Binary {
                abs_path,
                size_bytes,
            },
        }),
    }
}

pub fn write_workspace_file(
    workspace_root: &Path,
    rel_file: &str,
    content: &str,
) -> Result<String, String> {
    if content.len() > MAX_WRITE_TEXT_BYTES {
        return Err("file content exceeds 2 MiB limit".to_string());
    }
    let (target_path, rel_norm) = resolve_sandboxed_path(workspace_root, rel_file, false)?;
    let ext = target_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    if !is_writable_text_ext(ext) {
        return Err(format!(
            "extension '.{ext}' is not allowed for editor writes"
        ));
    }
    atomic_write_text(&target_path, content, ".wsfile.").map_err(|e| e.to_string())?;
    Ok(rel_norm)
}

/// Simple RFC-4180-compatible CSV parser for the native `egui_extras::TableBuilder` grid.
pub fn parse_csv_rows(text: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if in_quotes {
            if ch == '"' && i + 1 < chars.len() && chars[i + 1] == '"' {
                field.push('"');
                i += 2;
                continue;
            } else if ch == '"' {
                in_quotes = false;
            } else {
                field.push(ch);
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == ',' {
            row.push(std::mem::take(&mut field));
        } else if ch == '\n' || ch == '\r' {
            if ch == '\r' && i + 1 < chars.len() && chars[i + 1] == '\n' {
                i += 1;
            }
            row.push(std::mem::take(&mut field));
            if row.iter().any(|c| !c.is_empty()) {
                rows.push(std::mem::take(&mut row));
            } else {
                row.clear();
            }
        } else {
            field.push(ch);
        }
        i += 1;
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

pub fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Strips Windows extended-length verbatim path prefixes (`\\?\` and `\\?\UNC\`) returned by
/// `std::fs::canonicalize()` so `egui_extras` image loaders and `explorer.exe` work reliably.
pub fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// Converts a local filesystem path (including Windows `\\?\D:\...` canonicalized paths and
/// spaces) into a clean `file:///` URI compatible with `egui::Image::from_uri`.
pub fn path_to_file_uri(path: &Path) -> String {
    let clean = strip_windows_verbatim_prefix(path);
    let norm = clean.to_string_lossy().replace('\\', "/");
    let encoded = norm.replace(' ', "%20");
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

/// Extracts a human-readable error message from a JSON API error body (`{"error":"..."}`),
/// falling back to trimmed UTF-8 text.
pub fn extract_api_error_message(body: &[u8]) -> String {
    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(body)
        && let Some(msg) = val.get("error").and_then(|v| v.as_str())
        && !msg.trim().is_empty()
    {
        return msg.trim().to_string();
    }
    let text = String::from_utf8_lossy(body).trim().to_string();
    if text.is_empty() {
        "Unknown error".to_string()
    } else {
        text
    }
}
