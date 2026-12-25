//! Core `file` toolset: `read_file`, `write_file`, `patch` (replace + V4A), `search_files`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use globset::GlobBuilder;
use hermes_sandbox::{ExecRequest, TerminalBackend};
use hermes_types::traits::{Tool, ToolContext};
use hermes_types::wire::{ToolDefinition, ToolResult};
use hermes_types::{HermesError, Result};
use ignore::WalkBuilder;
use regex::RegexBuilder;
use serde_json::{Value, json};

const DEFAULT_READ_LIMIT: usize = 500;
const DEFAULT_MAX_READ_CHARS: usize = 100_000;
const DEFAULT_SEARCH_LIMIT: usize = 50;

fn resolve_path(raw: &str, cwd: &Path) -> PathBuf {
    let expanded = if let Some(rest) = raw.strip_prefix("~/") {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(|h| PathBuf::from(h).join(rest))
            .unwrap_or_else(|| PathBuf::from(raw))
    } else {
        PathBuf::from(raw)
    };
    if expanded.is_absolute() {
        expanded
    } else {
        cwd.join(expanded)
    }
}

fn format_numbered_lines(content: &str, offset: usize, limit: usize) -> Value {
    let lines: Vec<&str> = content.lines().collect();
    let total_lines = lines.len();
    let start_idx = offset.saturating_sub(1).min(total_lines);
    let end_idx = (start_idx + limit).min(total_lines);

    let mut kept_lines = Vec::new();
    let mut running_chars = 0usize;
    let mut truncated_by_chars = false;

    for (idx, line) in lines[start_idx..end_idx].iter().enumerate() {
        let lineno = start_idx + idx + 1;
        let formatted = format!("{lineno}|{line}");
        let add = formatted.len() + usize::from(!kept_lines.is_empty());
        if running_chars + add > DEFAULT_MAX_READ_CHARS && !kept_lines.is_empty() {
            truncated_by_chars = true;
            break;
        }
        if running_chars + add > DEFAULT_MAX_READ_CHARS {
            kept_lines.push(formatted.chars().take(DEFAULT_MAX_READ_CHARS).collect());
            truncated_by_chars = true;
            break;
        }
        kept_lines.push(formatted);
        running_chars += add;
    }

    let lines_returned = kept_lines.len();
    let next_offset = start_idx + lines_returned + 1;
    let truncated = truncated_by_chars || end_idx < total_lines;
    let mut out = json!({
        "content": kept_lines.join("\n"),
        "total_lines": total_lines,
        "offset": offset.max(1),
        "lines_returned": lines_returned,
        "truncated": truncated,
    });
    if truncated && next_offset <= total_lines {
        out["next_offset"] = json!(next_offset);
    }
    out
}

/// `read_file` tool (parallel-safe, path-scoped reader).
pub struct ReadFileTool {
    backend: Arc<dyn TerminalBackend>,
}

impl ReadFileTool {
    pub fn new(backend: Arc<dyn TerminalBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl Tool for ReadFileTool {
    fn name(&self) -> &str {
        "read_file"
    }

    fn toolset(&self) -> &str {
        "file"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "read_file".to_string(),
            description: "Read a file's contents with line numbers (1-indexed offset & limit) or list a directory.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File or directory path to read" },
                    "offset": { "type": "integer", "description": "1-based starting line number (default 1)" },
                    "limit": { "type": "integer", "description": "Maximum number of lines to return (default 500)" }
                },
                "required": ["path"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolResult> {
        let Some(raw_path) = args.get("path").and_then(Value::as_str) else {
            return Ok(ToolResult::error("missing required parameter `path`"));
        };
        let offset = args
            .get("offset")
            .and_then(Value::as_u64)
            .map(|v| v.max(1) as usize)
            .unwrap_or(1);
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|v| v.max(1) as usize)
            .unwrap_or(DEFAULT_READ_LIMIT);

        if self.backend.uses_host_filesystem() {
            let resolved = resolve_path(raw_path, &ctx.cwd);
            if resolved.is_dir() {
                let mut entries = Vec::new();
                let Ok(rd) = fs::read_dir(&resolved) else {
                    return Ok(ToolResult::error(format!(
                        "failed to list directory '{}'",
                        resolved.display()
                    )));
                };
                for item in rd.flatten() {
                    let name = item.file_name().to_string_lossy().to_string();
                    let suffix = if item.path().is_dir() { "/" } else { "" };
                    entries.push(format!("{name}{suffix}"));
                }
                entries.sort();
                return Ok(ToolResult::text(
                    json!({
                        "path": resolved.to_string_lossy(),
                        "is_directory": true,
                        "entries": entries,
                    })
                    .to_string(),
                ));
            }
            match fs::read(&resolved) {
                Ok(bytes) => {
                    let text = String::from_utf8_lossy(&bytes);
                    let mut payload = format_numbered_lines(&text, offset, limit);
                    payload["path"] = json!(resolved.to_string_lossy());
                    Ok(ToolResult::text(payload.to_string()))
                }
                Err(e) => Ok(ToolResult::error(format!(
                    "failed to read '{}': {e}",
                    resolved.display()
                ))),
            }
        } else {
            match self.backend.fetch_file(raw_path).await {
                Ok(bytes) => {
                    let text = String::from_utf8_lossy(&bytes);
                    let mut payload = format_numbered_lines(&text, offset, limit);
                    payload["path"] = json!(raw_path);
                    Ok(ToolResult::text(payload.to_string()))
                }
                Err(e) => Ok(ToolResult::error(format!(
                    "failed to fetch remote file '{raw_path}': {e}"
                ))),
            }
        }
    }
}

/// `write_file` tool (path-scoped writer).
pub struct WriteFileTool {
    backend: Arc<dyn TerminalBackend>,
}

impl WriteFileTool {
    pub fn new(backend: Arc<dyn TerminalBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl Tool for WriteFileTool {
    fn name(&self) -> &str {
        "write_file"
    }

    fn toolset(&self) -> &str {
        "file"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "write_file".to_string(),
            description: "Write or overwrite a file with UTF-8 content, creating parent directories if needed.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Destination file path" },
                    "content": { "type": "string", "description": "Full text content to write" }
                },
                "required": ["path", "content"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolResult> {
        let Some(raw_path) = args.get("path").and_then(Value::as_str) else {
            return Ok(ToolResult::error("missing required parameter `path`"));
        };
        let Some(content) = args.get("content").and_then(Value::as_str) else {
            return Ok(ToolResult::error("missing required parameter `content`"));
        };

        if self.backend.uses_host_filesystem() {
            let resolved = resolve_path(raw_path, &ctx.cwd);
            if let Some(parent) = resolved.parent()
                && !parent.as_os_str().is_empty()
                && let Err(e) = fs::create_dir_all(parent)
            {
                return Ok(ToolResult::error(format!(
                    "failed to create parent directory '{}': {e}",
                    parent.display()
                )));
            }
            if let Err(e) = fs::write(&resolved, content) {
                return Ok(ToolResult::error(format!(
                    "failed to write '{}': {e}",
                    resolved.display()
                )));
            }
            Ok(ToolResult::text(
                json!({
                    "status": "ok",
                    "path": resolved.to_string_lossy(),
                    "bytes_written": content.len(),
                })
                .to_string(),
            ))
        } else {
            let mut req = ExecRequest::new(format!(
                "mkdir -p \"$(dirname '{}')\" && cat > '{}'",
                raw_path.replace('\'', "'\\''"),
                raw_path.replace('\'', "'\\''")
            ));
            req.stdin_data = Some(content.to_string());
            req.cancel = ctx.cancel_token.clone();
            match self.backend.execute(req).await {
                Ok(out) if out.returncode == 0 => Ok(ToolResult::text(
                    json!({
                        "status": "ok",
                        "path": raw_path,
                        "bytes_written": content.len(),
                    })
                    .to_string(),
                )),
                Ok(out) => Ok(ToolResult::error(format!(
                    "remote write failed (exit {}): {}",
                    out.returncode, out.output
                ))),
                Err(e) => Ok(ToolResult::error(format!("remote write failed: {e}"))),
            }
        }
    }
}

/// Apply a V4A unified patch (`*** Begin Patch` ... `*** End Patch`) against `cwd`.
fn apply_v4a_patch(patch_text: &str, cwd: &Path) -> Result<Vec<String>> {
    let lines: Vec<&str> = patch_text.lines().collect();
    let mut i = 0usize;
    let mut touched = Vec::new();

    while i < lines.len() {
        let line = lines[i].trim_end_matches('\r');
        if let Some(rel) = line.strip_prefix("*** Add File: ") {
            let target = resolve_path(rel.trim(), cwd);
            i += 1;
            let mut body = Vec::new();
            while i < lines.len() && !lines[i].starts_with("*** ") {
                let l = lines[i].trim_end_matches('\r');
                body.push(l.strip_prefix('+').unwrap_or(l));
                i += 1;
            }
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&target, body.join("\n"))?;
            touched.push(target.to_string_lossy().to_string());
            continue;
        }
        if let Some(rel) = line.strip_prefix("*** Delete File: ") {
            let target = resolve_path(rel.trim(), cwd);
            if target.exists() {
                fs::remove_file(&target)?;
            }
            touched.push(target.to_string_lossy().to_string());
            i += 1;
            continue;
        }
        if let Some(rel) = line.strip_prefix("*** Update File: ") {
            let target = resolve_path(rel.trim(), cwd);
            let mut content = fs::read_to_string(&target).map_err(|e| HermesError::Tool {
                tool: "patch".to_string(),
                message: format!("failed to read '{}' for V4A update: {e}", target.display()),
            })?;
            i += 1;
            while i < lines.len() && !lines[i].starts_with("*** ") {
                if lines[i].starts_with("@@") {
                    i += 1;
                    let mut old_block = Vec::new();
                    let mut new_block = Vec::new();
                    while i < lines.len()
                        && !lines[i].starts_with("@@")
                        && !lines[i].starts_with("*** ")
                    {
                        let l = lines[i].trim_end_matches('\r');
                        if let Some(rest) = l.strip_prefix('-') {
                            old_block.push(rest);
                        } else if let Some(rest) = l.strip_prefix('+') {
                            new_block.push(rest);
                        } else if let Some(rest) = l.strip_prefix(' ') {
                            old_block.push(rest);
                            new_block.push(rest);
                        } else {
                            old_block.push(l);
                            new_block.push(l);
                        }
                        i += 1;
                    }
                    let old_str = old_block.join("\n");
                    let new_str = new_block.join("\n");
                    if !old_str.is_empty() {
                        if !content.contains(&old_str) {
                            return Err(HermesError::Tool {
                                tool: "patch".to_string(),
                                message: format!(
                                    "V4A hunk context not found in '{}'",
                                    target.display()
                                ),
                            });
                        }
                        content = content.replacen(&old_str, &new_str, 1);
                    }
                } else {
                    i += 1;
                }
            }
            fs::write(&target, content)?;
            touched.push(target.to_string_lossy().to_string());
            continue;
        }
        i += 1;
    }

    if touched.is_empty() {
        return Err(HermesError::Tool {
            tool: "patch".to_string(),
            message: "no file operations found in V4A patch".to_string(),
        });
    }
    Ok(touched)
}

/// `patch` tool supporting exact `replace` mode and V4A `patch` mode.
pub struct PatchTool;

#[async_trait]
impl Tool for PatchTool {
    fn name(&self) -> &str {
        "patch"
    }

    fn toolset(&self) -> &str {
        "file"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "patch".to_string(),
            description: "Edit files via exact string replacement (mode='replace') or V4A unified diff (mode='patch').".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "mode": { "type": "string", "enum": ["replace", "patch"] },
                    "path": { "type": "string", "description": "File path (for replace mode)" },
                    "old_string": { "type": "string", "description": "Exact text to replace" },
                    "new_string": { "type": "string", "description": "Replacement text" },
                    "replace_all": { "type": "boolean", "description": "Replace all occurrences (default false)" },
                    "patch": { "type": "string", "description": "V4A patch text (for patch mode)" }
                }
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolResult> {
        let mode = args.get("mode").and_then(Value::as_str).unwrap_or_else(|| {
            if args.get("patch").is_some() {
                "patch"
            } else {
                "replace"
            }
        });

        if mode == "patch" {
            let Some(patch_text) = args.get("patch").and_then(Value::as_str) else {
                return Ok(ToolResult::error(
                    "missing required parameter `patch` for mode='patch'",
                ));
            };
            return match apply_v4a_patch(patch_text, &ctx.cwd) {
                Ok(files) => Ok(ToolResult::text(
                    json!({ "status": "ok", "mode": "patch", "files_modified": files }).to_string(),
                )),
                Err(e) => Ok(ToolResult::error(e.to_string())),
            };
        }

        let Some(raw_path) = args.get("path").and_then(Value::as_str) else {
            return Ok(ToolResult::error("missing required parameter `path`"));
        };
        let Some(old_string) = args.get("old_string").and_then(Value::as_str) else {
            return Ok(ToolResult::error("missing required parameter `old_string`"));
        };
        let Some(new_string) = args.get("new_string").and_then(Value::as_str) else {
            return Ok(ToolResult::error("missing required parameter `new_string`"));
        };
        let replace_all = args
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let resolved = resolve_path(raw_path, &ctx.cwd);
        let content = match fs::read_to_string(&resolved) {
            Ok(c) => c,
            Err(e) => {
                return Ok(ToolResult::error(format!(
                    "failed to read '{}': {e}",
                    resolved.display()
                )));
            }
        };

        let count = content.matches(old_string).count();
        if count == 0 {
            return Ok(ToolResult::error(format!(
                "old_string not found in '{}'",
                resolved.display()
            )));
        }
        if count > 1 && !replace_all {
            return Ok(ToolResult::error(format!(
                "old_string matched {count} locations in '{}'; provide more context or set replace_all=true",
                resolved.display()
            )));
        }

        let updated = if replace_all {
            content.replace(old_string, new_string)
        } else {
            content.replacen(old_string, new_string, 1)
        };
        if let Err(e) = fs::write(&resolved, &updated) {
            return Ok(ToolResult::error(format!(
                "failed to write '{}': {e}",
                resolved.display()
            )));
        }

        Ok(ToolResult::text(
            json!({
                "status": "ok",
                "mode": "replace",
                "path": resolved.to_string_lossy(),
                "replacements": if replace_all { count } else { 1 },
            })
            .to_string(),
        ))
    }
}

/// `search_files` tool (ripgrep-style via `ignore` + `regex` + `globset`, plus remote backend fallback).
pub struct SearchFilesTool {
    backend: Arc<dyn TerminalBackend>,
}

impl SearchFilesTool {
    pub fn new(backend: Arc<dyn TerminalBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl Tool for SearchFilesTool {
    fn name(&self) -> &str {
        "search_files"
    }

    fn toolset(&self) -> &str {
        "file"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "search_files".to_string(),
            description: "Search file contents (regex) or file paths (glob) respecting .gitignore."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Regex pattern (for target='content') or glob (for target='files')" },
                    "target": { "type": "string", "enum": ["content", "files"], "description": "Search mode (default 'content')" },
                    "path": { "type": "string", "description": "Root directory or file to search (default cwd)" },
                    "file_glob": { "type": "string", "description": "Optional filename glob filter (e.g. '*.rs')" },
                    "case_insensitive": { "type": "boolean", "description": "Case-insensitive search (default false)" },
                    "limit": { "type": "integer", "description": "Max matches to return (default 50)" }
                },
                "required": ["pattern"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolResult> {
        let Some(pattern) = args.get("pattern").and_then(Value::as_str) else {
            return Ok(ToolResult::error("missing required parameter `pattern`"));
        };
        let target = args
            .get("target")
            .and_then(Value::as_str)
            .unwrap_or("content");
        let raw_path = args.get("path").and_then(Value::as_str).unwrap_or(".");
        let file_glob = args.get("file_glob").and_then(Value::as_str);
        let case_insensitive = args
            .get("case_insensitive")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|v| v.max(1) as usize)
            .unwrap_or(DEFAULT_SEARCH_LIMIT);

        if !self.backend.uses_host_filesystem() {
            let cmd = if target == "files" {
                format!(
                    "find '{}' -name '{}' 2>/dev/null | head -n {limit}",
                    raw_path.replace('\'', "'\\''"),
                    pattern.replace('\'', "'\\''")
                )
            } else {
                let flag = if case_insensitive { "-ni" } else { "-n" };
                format!(
                    "grep -R {flag} -- '{}' '{}' 2>/dev/null | head -n {limit}",
                    pattern.replace('\'', "'\\''"),
                    raw_path.replace('\'', "'\\''")
                )
            };
            let mut req = ExecRequest::new(cmd);
            req.cancel = ctx.cancel_token.clone();
            return match self.backend.execute(req).await {
                Ok(out) => Ok(ToolResult::text(
                    json!({ "target": target, "output": out.output }).to_string(),
                )),
                Err(e) => Ok(ToolResult::error(format!("remote search failed: {e}"))),
            };
        }

        let root = resolve_path(raw_path, &ctx.cwd);
        let file_matcher = match file_glob {
            Some(g) => match GlobBuilder::new(g)
                .case_insensitive(case_insensitive)
                .build()
            {
                Ok(glob) => Some(glob.compile_matcher()),
                Err(e) => return Ok(ToolResult::error(format!("invalid file_glob '{g}': {e}"))),
            },
            None => None,
        };

        if target == "files" {
            let pat_glob = match GlobBuilder::new(pattern)
                .case_insensitive(case_insensitive)
                .build()
            {
                Ok(g) => g.compile_matcher(),
                Err(e) => return Ok(ToolResult::error(format!("invalid glob '{pattern}': {e}"))),
            };
            let mut files = Vec::new();
            for entry in WalkBuilder::new(&root).build().flatten() {
                if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                    continue;
                }
                let path = entry.path();
                let rel = path.strip_prefix(&root).unwrap_or(path);
                let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if pat_glob.is_match(rel) || pat_glob.is_match(fname) {
                    files.push(path.to_string_lossy().to_string());
                    if files.len() >= limit {
                        break;
                    }
                }
            }
            return Ok(ToolResult::text(
                json!({ "target": "files", "count": files.len(), "files": files }).to_string(),
            ));
        }

        let regex = match RegexBuilder::new(pattern)
            .case_insensitive(case_insensitive)
            .build()
        {
            Ok(re) => re,
            Err(e) => return Ok(ToolResult::error(format!("invalid regex '{pattern}': {e}"))),
        };

        let mut matches = Vec::new();
        for entry in WalkBuilder::new(&root).build().flatten() {
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                continue;
            }
            let path = entry.path();
            if let Some(ref fm) = file_matcher {
                let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if !fm.is_match(fname) && !fm.is_match(path) {
                    continue;
                }
            }
            let Ok(text) = fs::read_to_string(path) else {
                continue;
            };
            for (idx, line) in text.lines().enumerate() {
                if regex.is_match(line) {
                    matches.push(json!({
                        "path": path.to_string_lossy(),
                        "line": idx + 1,
                        "text": line,
                    }));
                    if matches.len() >= limit {
                        break;
                    }
                }
            }
            if matches.len() >= limit {
                break;
            }
        }

        Ok(ToolResult::text(
            json!({
                "target": "content",
                "count": matches.len(),
                "matches": matches,
            })
            .to_string(),
        ))
    }
}
