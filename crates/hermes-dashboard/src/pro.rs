//! Wave 8 Dashboard Pro handlers:
//! - MCP Server Manager CRUD + live `McpConnectionTester` hook (zero plaintext secret leak)
//! - Safe `Settings & .env` editor (masked secret previews, line/comment-preserving `.env` writer)
//! - One-click `.tar.gz` full profile backup (strictly excluding `.env`, `auth.json`, `.vault_key`)
//! - Process RSS memory helper for `/api/dashboard/system`.

use std::collections::BTreeMap;
use std::path::Path;

use async_trait::async_trait;
use flate2::Compression;
use flate2::write::GzEncoder;
use hermes_memory::fs_utils::atomic_write_text;
use hermes_memory::sqlite::SessionDb;
use hermes_types::config::{BudgetExceededAction, HermesConfig, McpServerConfig};
use hermes_types::paths::HermesPaths;
use serde_json::{Value, json};

use crate::{DashboardHttpResponse, DashboardState};

/// Dependency-inverted async hook injected by `hermes-cli` (`LiveMcpConnectionTester`)
/// so `POST /api/dashboard/mcp/test` performs a real `McpManager::connect_server` probe
/// without introducing a cyclic dependency from `hermes-dashboard` to `hermes-tools`.
#[async_trait]
pub trait McpConnectionTester: Send + Sync {
    async fn test_server(&self, name: &str, cfg: &McpServerConfig) -> Result<Vec<String>, String>;
}

/// Mask a secret value for safe display (`sk-2c...401a` or `***` for short values).
pub fn mask_secret_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        "***".to_string()
    } else {
        let prefix: String = chars[..4].iter().collect();
        let suffix: String = chars[chars.len() - 4..].iter().collect();
        format!("{prefix}...{suffix}")
    }
}

/// Returns `true` if `val` is empty or looks like a masked placeholder (`***`, `sk-2...401a`, etc.)
/// so `PUT` preserves the existing stored secret instead of overwriting it with asterisks.
pub fn is_masked_placeholder(val: &str) -> bool {
    let t = val.trim();
    t.is_empty() || t == "***" || t.contains("***") || (t.len() <= 14 && t.contains("..."))
}

fn is_valid_mcp_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn infer_mcp_transport(cfg: &McpServerConfig) -> String {
    if let Some(ref t) = cfg.transport
        && !t.trim().is_empty()
    {
        return t.trim().to_ascii_lowercase();
    }
    if cfg.url.as_deref().is_some_and(|u| !u.trim().is_empty()) {
        "http".to_string()
    } else {
        "stdio".to_string()
    }
}

fn redact_mcp_server_json(name: &str, cfg: &McpServerConfig) -> Value {
    let has_bearer_token = cfg
        .bearer_token
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let env_keys: Vec<String> = cfg.env.keys().cloned().collect();
    let env_masked: BTreeMap<String, String> = cfg
        .env
        .keys()
        .map(|k| (k.clone(), "***".to_string()))
        .collect();
    json!({
        "name": name,
        "enabled": cfg.enabled,
        "transport": infer_mcp_transport(cfg),
        "command": cfg.command,
        "args": cfg.args,
        "url": cfg.url,
        "deferred": cfg.deferred,
        "include_tools": cfg.include_tools,
        "exclude_tools": cfg.exclude_tools,
        "timeout": cfg.timeout,
        "connect_timeout": cfg.connect_timeout,
        "has_bearer_token": has_bearer_token,
        "bearer_token_masked": if has_bearer_token { Some("***") } else { None },
        "env_keys": env_keys,
        "env_masked": env_masked,
    })
}

pub fn handle_mcp_get(
    state: &DashboardState,
    profile_param: Option<&str>,
) -> DashboardHttpResponse {
    let (prof_name, prof_dir) = match state.resolve_profile_dir(profile_param) {
        Ok(v) => v,
        Err(e) => return DashboardHttpResponse::json(400, &json!({ "error": e })),
    };
    let paths = HermesPaths::from_home(&prof_dir);
    let cfg = HermesConfig::load(&paths).unwrap_or_default();
    let servers: Vec<Value> = cfg
        .mcp_servers
        .iter()
        .map(|(name, srv)| redact_mcp_server_json(name, srv))
        .collect();
    DashboardHttpResponse::json(200, &json!({ "profile": prof_name, "servers": servers }))
}

pub fn handle_mcp_put(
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
    let name = val
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if !is_valid_mcp_name(name) {
        return DashboardHttpResponse::json(
            400,
            &json!({ "error": "invalid MCP server name (use alphanumeric, '-', '_', '.')" }),
        );
    }

    let paths = HermesPaths::from_home(&prof_dir);
    let mut cfg = HermesConfig::load(&paths).unwrap_or_default();
    let existing = cfg.mcp_servers.get(name).cloned();
    let mut srv = existing.clone().unwrap_or_default();

    if let Some(en) = val.get("enabled").and_then(Value::as_bool) {
        srv.enabled = en;
    }
    if let Some(tr) = val.get("transport").and_then(Value::as_str) {
        let t = tr.trim().to_ascii_lowercase();
        srv.transport = if t.is_empty() { None } else { Some(t) };
    }
    if let Some(cmd) = val.get("command").and_then(Value::as_str) {
        let c = cmd.trim();
        srv.command = if c.is_empty() {
            None
        } else {
            Some(c.to_string())
        };
    }
    if let Some(url) = val.get("url").and_then(Value::as_str) {
        let u = url.trim();
        srv.url = if u.is_empty() {
            None
        } else {
            Some(u.to_string())
        };
    }
    if let Some(arr) = val.get("args").and_then(Value::as_array) {
        srv.args = arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
    }
    if let Some(def) = val.get("deferred").and_then(Value::as_bool) {
        srv.deferred = def;
    }
    if let Some(arr) = val.get("include_tools").and_then(Value::as_array) {
        srv.include_tools = arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
    }
    if let Some(arr) = val.get("exclude_tools").and_then(Value::as_array) {
        srv.exclude_tools = arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
    }
    // Preserve existing bearer_token when omitted or masked!
    if let Some(tok_val) = val.get("bearer_token") {
        if tok_val.is_null() {
            // keep existing
        } else if let Some(tok_str) = tok_val.as_str()
            && !is_masked_placeholder(tok_str)
        {
            srv.bearer_token = Some(tok_str.trim().to_string());
        }
    }
    // Merge env map, preserving existing secret values when masked or blank.
    if let Some(env_obj) = val.get("env").and_then(Value::as_object) {
        let old_env = existing.as_ref().map(|e| &e.env);
        let mut next_env = BTreeMap::new();
        for (k, v) in env_obj {
            let key = k.trim();
            if key.is_empty() {
                continue;
            }
            let raw_v = v.as_str().unwrap_or("");
            if is_masked_placeholder(raw_v) {
                if let Some(prev) = old_env.and_then(|m| m.get(key)) {
                    next_env.insert(key.to_string(), prev.clone());
                }
            } else {
                next_env.insert(key.to_string(), raw_v.to_string());
            }
        }
        srv.env = next_env;
    }

    if srv.command.is_none() && srv.url.is_none() {
        return DashboardHttpResponse::json(
            400,
            &json!({ "error": "MCP server requires either 'command' (stdio) or 'url' (http/sse)" }),
        );
    }

    let redacted = redact_mcp_server_json(name, &srv);
    cfg.mcp_servers.insert(name.to_string(), srv);
    if let Err(e) = cfg.save_to_path(&paths.config_path()) {
        return DashboardHttpResponse::json(
            500,
            &json!({ "error": format!("failed to save config.yaml: {e}") }),
        );
    }
    DashboardHttpResponse::json(
        200,
        &json!({ "ok": true, "profile": prof_name, "server": redacted }),
    )
}

pub fn handle_mcp_delete(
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
    let name = query
        .get("name")
        .map(String::as_str)
        .or_else(|| val.get("name").and_then(Value::as_str))
        .map(str::trim)
        .unwrap_or("");
    if name.is_empty() {
        return DashboardHttpResponse::json(400, &json!({ "error": "missing MCP server 'name'" }));
    }
    let paths = HermesPaths::from_home(&prof_dir);
    let mut cfg = HermesConfig::load(&paths).unwrap_or_default();
    let deleted = cfg.mcp_servers.remove(name).is_some();
    if deleted && let Err(e) = cfg.save_to_path(&paths.config_path()) {
        return DashboardHttpResponse::json(
            500,
            &json!({ "error": format!("failed to save config.yaml: {e}") }),
        );
    }
    DashboardHttpResponse::json(
        200,
        &json!({ "ok": true, "profile": prof_name, "name": name, "deleted": deleted }),
    )
}

pub async fn handle_mcp_test(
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
    let name = val
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let paths = HermesPaths::from_home(&prof_dir);
    let cfg = HermesConfig::load(&paths).unwrap_or_default();
    let Some(srv_cfg) = cfg.mcp_servers.get(name) else {
        return DashboardHttpResponse::json(
            404,
            &json!({ "ok": false, "name": name, "tools_count": 0, "tools": [], "error": format!("MCP server '{name}' not found") }),
        );
    };
    let Some(ref tester) = state.mcp_tester else {
        return DashboardHttpResponse::json(
            200,
            &json!({
                "ok": false,
                "profile": prof_name,
                "name": name,
                "tools_count": 0,
                "tools": [],
                "error": "live MCP tester not attached to this dashboard instance"
            }),
        );
    };

    match tokio::time::timeout(
        std::time::Duration::from_secs(10),
        tester.test_server(name, srv_cfg),
    )
    .await
    {
        Ok(Ok(tools)) => DashboardHttpResponse::json(
            200,
            &json!({
                "ok": true,
                "profile": prof_name,
                "name": name,
                "tools_count": tools.len(),
                "tools": tools,
                "error": Value::Null,
            }),
        ),
        Ok(Err(e)) => DashboardHttpResponse::json(
            200,
            &json!({
                "ok": false,
                "profile": prof_name,
                "name": name,
                "tools_count": 0,
                "tools": [],
                "error": hermes_types::redaction::sanitize_error_text(&e),
            }),
        ),
        Err(_) => DashboardHttpResponse::json(
            200,
            &json!({
                "ok": false,
                "profile": prof_name,
                "name": name,
                "tools_count": 0,
                "tools": [],
                "error": "connection timed out after 10s",
            }),
        ),
    }
}

/// Read `.env` entries into a masked summary (never returns plaintext secret values).
fn read_masked_dotenv_entries(env_path: &Path) -> Vec<Value> {
    let Ok(raw_full) = std::fs::read_to_string(env_path) else {
        return Vec::new();
    };
    let raw = raw_full.strip_prefix('\u{FEFF}').unwrap_or(&raw_full);
    let mut entries = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        let Some((k, v)) = body.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if key.is_empty() {
            continue;
        }
        let unquoted = v.trim().trim_matches('"').trim_matches('\'').trim();
        let is_set = !unquoted.is_empty();
        entries.push(json!({
            "key": key,
            "is_set": is_set,
            "masked_preview": mask_secret_value(unquoted),
        }));
    }
    entries
}

/// Update `$HERMES_HOME/.env` while preserving comments and untouched lines,
/// writing UTF-8 without BOM via `atomic_write_text` (`0o600` on Unix).
fn apply_dotenv_updates(env_path: &Path, updates: &[Value]) -> Result<(), String> {
    let existing_raw = std::fs::read_to_string(env_path).unwrap_or_default();
    let existing = existing_raw
        .strip_prefix('\u{FEFF}')
        .unwrap_or(&existing_raw);
    let mut lines: Vec<String> = existing.lines().map(str::to_string).collect();

    for upd in updates {
        let key = upd
            .get("key")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(format!("invalid .env key '{key}'"));
        }
        let delete = upd.get("delete").and_then(Value::as_bool).unwrap_or(false);
        let value_opt = upd.get("value").and_then(Value::as_str);

        let find_idx = lines.iter().position(|line| {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') {
                return false;
            }
            let b = t.strip_prefix("export ").unwrap_or(t);
            b.split_once('=').is_some_and(|(k, _)| k.trim() == key)
        });

        if delete {
            if let Some(idx) = find_idx {
                lines.remove(idx);
            }
            continue;
        }

        let Some(raw_val) = value_opt else {
            continue;
        };
        if is_masked_placeholder(raw_val) {
            continue;
        }
        if raw_val.contains(['\n', '\r']) {
            return Err(format!("invalid multiline value for .env key '{key}'"));
        }
        let formatted = if raw_val.contains([' ', '#', '"', '\'']) {
            format!("{key}=\"{}\"", raw_val.replace('"', "\\\""))
        } else {
            format!("{key}={raw_val}")
        };
        if let Some(idx) = find_idx {
            lines[idx] = formatted;
        } else {
            lines.push(formatted);
        }
    }

    let mut out = lines.join("\n");
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    atomic_write_text(env_path, &out, ".env.").map_err(|e| e.to_string())
}

pub fn handle_settings_get(
    state: &DashboardState,
    profile_param: Option<&str>,
) -> DashboardHttpResponse {
    let (prof_name, prof_dir) = match state.resolve_profile_dir(profile_param) {
        Ok(v) => v,
        Err(e) => return DashboardHttpResponse::json(400, &json!({ "error": e })),
    };
    let paths = HermesPaths::from_home(&prof_dir);
    let cfg = HermesConfig::load(&paths).unwrap_or_default();
    let env_entries = read_masked_dotenv_entries(&paths.env_path());

    DashboardHttpResponse::json(
        200,
        &json!({
            "profile": prof_name,
            "settings": {
                "model_default": cfg.model.default,
                "model_provider": cfg.model.provider,
                "delegation_max_spawn_depth": cfg.delegation.max_spawn_depth,
                "delegation_max_concurrent_children": cfg.delegation.max_concurrent_children,
                "semantic_enabled": cfg.extensions.semantic.enabled,
                "os_sandbox_enabled": cfg.extensions.os.enabled,
                "budget": {
                    "enabled": cfg.extensions.budget.enabled,
                    "daily_limit_usd": cfg.extensions.budget.daily_limit_usd,
                    "monthly_limit_usd": cfg.extensions.budget.monthly_limit_usd,
                    "per_session_limit_usd": cfg.extensions.budget.per_session_limit_usd,
                    "on_exceeded": cfg.extensions.budget.on_exceeded,
                }
            },
            "env_entries": env_entries,
        }),
    )
}

pub fn handle_settings_put(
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
    let paths = HermesPaths::from_home(&prof_dir);
    let mut cfg = HermesConfig::load(&paths).unwrap_or_default();

    if let Some(s) = val.get("settings").and_then(Value::as_object) {
        if let Some(m) = s.get("model_default").and_then(Value::as_str)
            && !m.trim().is_empty()
        {
            cfg.model.default = m.trim().to_string();
        }
        if let Some(p) = s.get("model_provider").and_then(Value::as_str)
            && !p.trim().is_empty()
        {
            cfg.model.provider = p.trim().to_string();
        }
        if let Some(d) = s.get("delegation_max_spawn_depth").and_then(Value::as_u64) {
            if d == 0 || d > 16 {
                return DashboardHttpResponse::json(
                    400,
                    &json!({ "error": "delegation_max_spawn_depth must be between 1 and 16" }),
                );
            }
            cfg.delegation.max_spawn_depth = d as usize;
        }
        if let Some(c) = s
            .get("delegation_max_concurrent_children")
            .and_then(Value::as_u64)
        {
            if c == 0 || c > 64 {
                return DashboardHttpResponse::json(
                    400,
                    &json!({ "error": "delegation_max_concurrent_children must be between 1 and 64" }),
                );
            }
            cfg.delegation.max_concurrent_children = c as usize;
        }
        if let Some(sem) = s.get("semantic_enabled").and_then(Value::as_bool) {
            cfg.extensions.semantic.enabled = sem;
        }
        if let Some(os_sb) = s.get("os_sandbox_enabled").and_then(Value::as_bool) {
            cfg.extensions.os.enabled = os_sb;
        }
        if let Some(b) = s.get("budget").and_then(Value::as_object) {
            if let Some(en) = b.get("enabled").and_then(Value::as_bool) {
                cfg.extensions.budget.enabled = en;
            }
            for (k, slot) in [
                (
                    "daily_limit_usd",
                    &mut cfg.extensions.budget.daily_limit_usd,
                ),
                (
                    "monthly_limit_usd",
                    &mut cfg.extensions.budget.monthly_limit_usd,
                ),
                (
                    "per_session_limit_usd",
                    &mut cfg.extensions.budget.per_session_limit_usd,
                ),
            ] {
                if let Some(v) = b.get(k) {
                    if v.is_null() {
                        *slot = None;
                    } else if let Some(num) = v.as_f64() {
                        if num < 0.0 || !num.is_finite() {
                            return DashboardHttpResponse::json(
                                400,
                                &json!({ "error": format!("{k} must be a non-negative finite number") }),
                            );
                        }
                        *slot = Some(num);
                    }
                }
            }
            if let Some(oe) = b.get("on_exceeded") {
                if let Ok(parsed) = serde_json::from_value::<BudgetExceededAction>(oe.clone()) {
                    cfg.extensions.budget.on_exceeded = parsed;
                } else if let Some(action_str) = oe.as_str() {
                    if action_str.eq_ignore_ascii_case("hard_stop") {
                        cfg.extensions.budget.on_exceeded = BudgetExceededAction::HardStop;
                    } else if let Some(fb) = b
                        .get("fallback_model")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                    {
                        cfg.extensions.budget.on_exceeded =
                            BudgetExceededAction::DowngradeToModel {
                                fallback_model: fb.trim().to_string(),
                            };
                    }
                }
            }
        }
        if let Err(e) = cfg.save_to_path(&paths.config_path()) {
            return DashboardHttpResponse::json(
                500,
                &json!({ "error": format!("failed to save config.yaml: {e}") }),
            );
        }
    }

    if let Some(updates) = val.get("env_updates").and_then(Value::as_array)
        && !updates.is_empty()
        && let Err(e) = apply_dotenv_updates(&paths.env_path(), updates)
    {
        return DashboardHttpResponse::json(400, &json!({ "error": e }));
    }

    let mut resp = handle_settings_get(state, Some(&prof_name));
    if resp.status == 200
        && let Ok(mut body_json) = serde_json::from_slice::<Value>(&resp.body)
    {
        body_json["ok"] = json!(true);
        resp.body = body_json.to_string().into_bytes();
    }
    resp
}

/// Returns `true` if a relative archive path must NEVER be included in a backup archive.
pub fn is_excluded_backup_path(rel_path: &str) -> bool {
    let norm = rel_path.replace('\\', "/").to_ascii_lowercase();
    let base = Path::new(&norm)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&norm);
    matches!(
        base,
        ".env" | "auth.json" | ".vault_key" | "browser_vault.json" | "id_rsa" | "id_ed25519"
    ) || base.starts_with(".env.")
        || base.ends_with(".key")
        || base.ends_with(".pem")
}

fn append_file_to_tar<W: std::io::Write>(
    tar: &mut tar::Builder<W>,
    archive_name: &str,
    disk_path: &Path,
) -> Result<(), String> {
    if is_excluded_backup_path(archive_name) || !disk_path.is_file() {
        return Ok(());
    }
    let bytes = std::fs::read(disk_path)
        .map_err(|e| format!("failed to read '{}' for backup: {e}", disk_path.display()))?;
    let mut header = tar::Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, archive_name, bytes.as_slice())
        .map_err(|e| format!("failed to append '{archive_name}' to backup tar: {e}"))
}

fn append_dir_recursive<W: std::io::Write>(
    tar: &mut tar::Builder<W>,
    base_archive_dir: &str,
    disk_dir: &Path,
) -> Result<(), String> {
    if !disk_dir.is_dir() {
        return Ok(());
    }
    let entries = std::fs::read_dir(disk_dir)
        .map_err(|e| format!("failed to read dir '{}': {e}", disk_dir.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let rel = format!("{base_archive_dir}/{name}");
        if is_excluded_backup_path(&rel) {
            continue;
        }
        if path.is_dir() {
            append_dir_recursive(tar, &rel, &path)?;
        } else if path.is_file() {
            append_file_to_tar(tar, &rel, &path)?;
        }
    }
    Ok(())
}

/// Build an in-memory `.tar.gz` backup of `config.yaml`, `SOUL.md`, `memories/`, `skills/`,
/// `cron/jobs.json`, and a consistent SQLite snapshot of `state.db`, strictly excluding
/// `.env`, `auth.json`, and `.vault_key`.
pub fn handle_backup_get(
    state: &DashboardState,
    profile_param: Option<&str>,
) -> DashboardHttpResponse {
    let (prof_name, prof_dir) = match state.resolve_profile_dir(profile_param) {
        Ok(v) => v,
        Err(e) => return DashboardHttpResponse::json(400, &json!({ "error": e })),
    };
    let paths = HermesPaths::from_home(&prof_dir);

    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    {
        let mut tar = tar::Builder::new(&mut gz);
        if let Err(e) = append_file_to_tar(&mut tar, "config.yaml", &paths.config_path())
            .and_then(|_| append_file_to_tar(&mut tar, "SOUL.md", &paths.soul_md_path()))
            .and_then(|_| append_dir_recursive(&mut tar, "memories", &paths.memories_dir()))
            .and_then(|_| append_dir_recursive(&mut tar, "skills", &paths.skills_dir()))
            .and_then(|_| {
                append_file_to_tar(
                    &mut tar,
                    "cron/jobs.json",
                    &paths.cron_dir().join("jobs.json"),
                )
            })
            .and_then(|_| {
                append_file_to_tar(&mut tar, "kanban.json", &prof_dir.join("kanban.json"))
            })
        {
            return DashboardHttpResponse::json(500, &json!({ "error": e }));
        }

        // Consistent SQLite snapshot of `state.db` using `VACUUM INTO` into a temp file.
        if paths.state_db_path().exists() {
            let snap_path = std::env::temp_dir().join(format!(
                "hermes_backup_{}.db",
                uuid::Uuid::new_v4().simple()
            ));
            let snap_ok = if let Ok((_, db)) = state.open_profile_db(Some(&prof_name)) {
                snapshot_sqlite_db(&db, &snap_path).is_ok()
            } else {
                false
            };
            if snap_ok {
                let _ = append_file_to_tar(&mut tar, "state.db", &snap_path);
                let _ = std::fs::remove_file(&snap_path);
            } else {
                let _ = append_file_to_tar(&mut tar, "state.db", &paths.state_db_path());
            }
        }

        if let Err(e) = tar.finish() {
            return DashboardHttpResponse::json(
                500,
                &json!({ "error": format!("failed to finalize backup tar: {e}") }),
            );
        }
    }

    let bytes = match gz.finish() {
        Ok(b) => b,
        Err(e) => {
            return DashboardHttpResponse::json(
                500,
                &json!({ "error": format!("failed to compress backup tar.gz: {e}") }),
            );
        }
    };
    let date_str = chrono::Utc::now().format("%Y%m%d").to_string();
    let filename = format!("hermes-backup-{prof_name}-{date_str}.tar.gz");
    DashboardHttpResponse {
        status: 200,
        content_type: "application/gzip",
        extra_headers: vec![(
            "Content-Disposition".to_string(),
            format!("attachment; filename=\"{filename}\""),
        )],
        body: bytes,
    }
}

fn snapshot_sqlite_db(db: &SessionDb, dest: &Path) -> Result<(), String> {
    let escaped = dest.to_string_lossy().replace('\'', "''");
    db.with_read(|conn| {
        conn.execute(&format!("VACUUM INTO '{escaped}'"), [])?;
        Ok(())
    })
    .map_err(|e| e.to_string())
}

/// Read current process RSS memory in MiB on Linux (`/proc/self/statm`), or `None` on other OSes.
pub fn read_process_rss_mb() -> Option<f64> {
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read_to_string("/proc/self/statm").ok()?;
        let rss_pages: u64 = raw.split_whitespace().nth(1)?.parse().ok()?;
        let bytes = rss_pages.saturating_mul(4096);
        Some((bytes as f64) / (1024.0 * 1024.0))
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}
