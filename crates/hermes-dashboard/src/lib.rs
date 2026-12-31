//! Embedded single-binary Web Dashboard, live SSE telemetry hub, `ext_budget_ledger`
//! observatory, multi-profile management, session APIs, and visual control APIs for `hermes-rs`.

pub mod approvals;
pub mod pro;
pub mod telemetry;
pub mod workspace;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use hermes_memory::budget::{BudgetGuard, daily_series_last_n_days, ensure_budget_ledger_schema};
use hermes_memory::files::{MemoryOp, MemoryStore, MemoryTarget, scan_memory_content};
use hermes_memory::fs_utils::atomic_write_text;
use hermes_memory::skills::{SkillSearchRoot, SkillTier, discover_skills};
use hermes_memory::sqlite::SessionDb;
use hermes_types::config::{BudgetConfig, DatabaseConfig, HermesConfig};
use hermes_types::constants::is_valid_profile_id;
use hermes_types::paths::HermesPaths;
use hermes_types::traits::{BudgetChecker, CronJobRecord, CronStore};
use hermes_types::wire::MessageContent;
use parking_lot::Mutex;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::approvals::DashboardApprovalQueue;
use crate::telemetry::DashboardTelemetryHub;

/// Embedded zero-Node SPA HTML compiled directly into the Rust binary.
pub const DASHBOARD_HTML: &str = include_str!("../assets/index.html");

#[derive(Debug, Clone)]
pub struct DashboardHttpResponse {
    pub status: u16,
    pub content_type: &'static str,
    pub extra_headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl DashboardHttpResponse {
    pub fn json(status: u16, value: &Value) -> Self {
        Self {
            status,
            content_type: "application/json",
            extra_headers: Vec::new(),
            body: value.to_string().into_bytes(),
        }
    }

    pub fn html(html: &str) -> Self {
        Self {
            status: 200,
            content_type: "text/html; charset=utf-8",
            extra_headers: Vec::new(),
            body: html.as_bytes().to_vec(),
        }
    }
}

/// Shared state mounted on `hermes-gateway`'s API server for `/dashboard` and `/api/dashboard/*`.
pub struct DashboardState {
    pub db: Arc<SessionDb>,
    pub budget_config: BudgetConfig,
    pub memory: Arc<Mutex<MemoryStore>>,
    pub skills_dir: PathBuf,
    pub soul_path: PathBuf,
    pub home_dir: PathBuf,
    pub workspace_dir: PathBuf,
    pub cron_store: Option<Arc<dyn CronStore>>,
    pub mcp_tester: Option<Arc<dyn pro::McpConnectionTester>>,
    pub started_at: Instant,
    pub telemetry: Arc<DashboardTelemetryHub>,
    pub approvals: Arc<DashboardApprovalQueue>,
}

impl DashboardState {
    pub fn new(
        db: Arc<SessionDb>,
        budget_config: BudgetConfig,
        memory: Arc<Mutex<MemoryStore>>,
        skills_dir: PathBuf,
        cron_store: Option<Arc<dyn CronStore>>,
    ) -> Self {
        let _ = ensure_budget_ledger_schema(&db);
        let telemetry = Arc::new(DashboardTelemetryHub::default());
        let approvals = Arc::new(DashboardApprovalQueue::new(Arc::clone(&telemetry)));
        let home_dir = skills_dir
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let soul_path = home_dir.join("SOUL.md");
        let workspace_dir = home_dir.clone();
        Self {
            db,
            budget_config,
            memory,
            skills_dir,
            soul_path,
            home_dir,
            workspace_dir,
            cron_store,
            mcp_tester: None,
            started_at: Instant::now(),
            telemetry,
            approvals,
        }
    }

    pub fn with_soul_path(mut self, path: PathBuf) -> Self {
        self.soul_path = path;
        self
    }

    pub fn with_home_dir(mut self, path: PathBuf) -> Self {
        self.soul_path = path.join("SOUL.md");
        if self.workspace_dir == self.home_dir {
            self.workspace_dir = path.clone();
        }
        self.home_dir = path;
        self
    }

    pub fn with_workspace_dir(mut self, path: PathBuf) -> Self {
        self.workspace_dir = path;
        self
    }

    pub fn with_mcp_tester(mut self, tester: Arc<dyn pro::McpConnectionTester>) -> Self {
        self.mcp_tester = Some(tester);
        self
    }

    /// Resolve a profile name (`None` / `"default"` -> `home_dir`, `<name>` -> `<root>/profiles/<name>`).
    pub fn resolve_profile_dir(&self, profile: Option<&str>) -> Result<(String, PathBuf), String> {
        let raw = profile.map(str::trim).unwrap_or("");
        if raw.is_empty() || raw.eq_ignore_ascii_case("default") {
            return Ok(("default".to_string(), self.home_dir.clone()));
        }
        if !is_valid_profile_id(raw) {
            return Err(format!(
                "invalid profile name '{raw}': must match ^[a-z0-9][a-z0-9_-]{{0,63}}$"
            ));
        }
        let root = HermesPaths::from_home(&self.home_dir).root();
        let tombstone = root.join("profiles").join(".deleted").join(raw);
        if tombstone.exists() {
            return Err(format!("profile '{raw}' has been deleted"));
        }
        Ok((raw.to_string(), root.join("profiles").join(raw)))
    }

    /// Open (or reuse) the `SessionDb` for the given profile.
    pub fn open_profile_db(
        &self,
        profile: Option<&str>,
    ) -> Result<(String, Arc<SessionDb>), String> {
        let (prof_name, prof_dir) = self.resolve_profile_dir(profile)?;
        if prof_name == "default" {
            return Ok((prof_name, Arc::clone(&self.db)));
        }
        std::fs::create_dir_all(&prof_dir).map_err(|e| e.to_string())?;
        let db = SessionDb::open(prof_dir.join("state.db"), &DatabaseConfig::default())
            .map_err(|e| e.to_string())?;
        Ok((prof_name, Arc::new(db)))
    }

    /// Inspect metadata for a single profile directory.
    fn inspect_profile_dir(name: &str, dir: &Path) -> Value {
        let paths = HermesPaths::from_home(dir);
        let cfg = HermesConfig::load(&paths).unwrap_or_default();
        let roots = vec![SkillSearchRoot {
            tier: SkillTier::Local,
            path: paths.skills_dir(),
        }];
        let skills_count = discover_skills(&roots).map(|m| m.len()).unwrap_or(0);
        let soul_path = paths.soul_md_path();
        let has_soul = std::fs::read_to_string(&soul_path)
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        json!({
            "name": name,
            "model": cfg.model.default,
            "skills_count": skills_count,
            "has_soul": has_soul,
            "path": dir,
        })
    }

    /// List `default` plus all named profiles under `<root>/profiles/*`.
    pub fn list_profiles(&self) -> Vec<Value> {
        let root = HermesPaths::from_home(&self.home_dir).root();
        let mut out = vec![Self::inspect_profile_dir("default", &root)];
        let profiles_dir = root.join("profiles");
        if let Ok(rd) = std::fs::read_dir(&profiles_dir) {
            let mut names: Vec<(String, PathBuf)> = rd
                .flatten()
                .filter_map(|e| {
                    let p = e.path();
                    if !p.is_dir() {
                        return None;
                    }
                    let name = e.file_name().to_string_lossy().to_string();
                    if name.starts_with('.') || !is_valid_profile_id(&name) {
                        return None;
                    }
                    Some((name, p))
                })
                .collect();
            names.sort_by(|a, b| a.0.cmp(&b.0));
            for (name, dir) in names {
                out.push(Self::inspect_profile_dir(&name, &dir));
            }
        }
        out
    }

    /// Aggregate daily, monthly, per-model, and per-session spend from `ext_budget_ledger`.
    pub fn budget_observatory(&self, profile: &str) -> Value {
        let db = self
            .open_profile_db(Some(profile))
            .map(|(_, d)| d)
            .unwrap_or_else(|_| Arc::clone(&self.db));
        let _ = ensure_budget_ledger_schema(&db);
        // Each profile has its own isolated `state.db`; pass `""` so rows recorded under
        // `"default"` or the profile's own name are all aggregated cleanly (DESK-05).
        let snap = BudgetGuard::new(Arc::clone(&db), self.budget_config.clone())
            .ok()
            .map(|g| g.snapshot(None, ""));

        let breakdown = db.with_read(|conn| {
            let mut by_model: BTreeMap<String, Value> = BTreeMap::new();
            let mut stmt = conn.prepare(
                "SELECT model, COUNT(*), COALESCE(SUM(input_tokens), 0), COALESCE(SUM(output_tokens), 0),
                        COALESCE(SUM(cost_usd), 0.0)
                 FROM ext_budget_ledger
                 GROUP BY model
                 ORDER BY SUM(cost_usd) DESC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, f64>(4)?,
                ))
            })?;
            for row in rows {
                let (model, calls, inp, out, cost) = row?;
                by_model.insert(
                    model,
                    json!({
                        "calls": calls,
                        "input_tokens": inp,
                        "output_tokens": out,
                        "cost_usd": cost,
                    }),
                );
            }

            let mut by_session: BTreeMap<String, f64> = BTreeMap::new();
            let mut s_stmt = conn.prepare(
                "SELECT session_id, COALESCE(SUM(cost_usd), 0.0)
                 FROM ext_budget_ledger
                 GROUP BY session_id
                 ORDER BY SUM(cost_usd) DESC LIMIT 50",
            )?;
            let s_rows = s_stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
            })?;
            for row in s_rows {
                let (sid, cost) = row?;
                by_session.insert(sid, cost);
            }
            Ok((by_model, by_session))
        });

        let (by_model, by_session) = breakdown.unwrap_or_default();
        let daily_series = daily_series_last_n_days(&db, "", 14);
        json!({
            "profile": profile,
            "snapshot": snap,
            "daily_series": daily_series,
            "by_model": by_model,
            "by_session": by_session,
        })
    }
}

fn read_profile_cron_jobs(prof_dir: &Path) -> Result<Vec<CronJobRecord>, String> {
    let path = prof_dir.join("cron").join("jobs.json");
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let val: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    if let Some(arr) = val.get("jobs") {
        serde_json::from_value(arr.clone()).map_err(|e| e.to_string())
    } else {
        serde_json::from_value(val).map_err(|e| e.to_string())
    }
}

fn write_profile_cron_jobs(prof_dir: &Path, jobs: &[CronJobRecord]) -> Result<(), String> {
    let path = prof_dir.join("cron").join("jobs.json");
    let payload =
        serde_json::to_string_pretty(&json!({ "jobs": jobs })).map_err(|e| e.to_string())?;
    atomic_write_text(&path, &payload, ".cron.").map_err(|e| e.to_string())
}

fn session_first_snippet(db: &SessionDb, session_id: &str) -> String {
    db.with_read(|conn| {
        let content: Option<String> = conn
            .query_row(
                "SELECT content FROM messages
                 WHERE session_id = ?1 AND active = 1 AND role = 'user' AND content IS NOT NULL
                 ORDER BY id ASC LIMIT 1",
                rusqlite::params![session_id],
                |r| r.get(0),
            )
            .ok();
        Ok(content.unwrap_or_default())
    })
    .unwrap_or_default()
    .chars()
    .take(80)
    .collect()
}

/// Route non-SSE `/dashboard` and `/api/dashboard/*` HTTP requests (without query parameters).
/// Returns `None` if `path` does not belong to the dashboard.
pub async fn handle_dashboard_http(
    state: &DashboardState,
    method: &str,
    path: &str,
    body: &[u8],
) -> Option<DashboardHttpResponse> {
    handle_dashboard_http_with_query(state, method, path, &BTreeMap::new(), body).await
}

/// Route non-SSE `/dashboard` and `/api/dashboard/*` HTTP requests with parsed query parameters
/// (supporting `?profile=<name>` across budget, memory, skills, cron, and sessions).
pub async fn handle_dashboard_http_with_query(
    state: &DashboardState,
    method: &str,
    path: &str,
    query: &BTreeMap<String, String>,
    body: &[u8],
) -> Option<DashboardHttpResponse> {
    if method == "GET" && (path == "/dashboard" || path == "/dashboard/") {
        return Some(DashboardHttpResponse::html(DASHBOARD_HTML));
    }
    if !path.starts_with("/api/dashboard/") {
        return None;
    }

    let profile_param = query.get("profile").map(String::as_str);

    // Dynamic session routes: `/api/dashboard/sessions/:id` and `/api/dashboard/sessions/:id/messages`
    if let Some(rest) = path.strip_prefix("/api/dashboard/sessions/") {
        if let Some(session_id) = rest.strip_suffix("/messages")
            && method == "GET"
        {
            let (prof_name, db) = match state.open_profile_db(profile_param) {
                Ok(v) => v,
                Err(e) => {
                    return Some(DashboardHttpResponse::json(400, &json!({ "error": e })));
                }
            };
            return match db.get_messages(session_id) {
                Ok(msgs) => {
                    let items: Vec<Value> = msgs
                        .into_iter()
                        .filter(|m| m.role != hermes_types::wire::Role::System)
                        .map(|m| {
                            let text = m
                                .content
                                .as_ref()
                                .map(MessageContent::as_text)
                                .unwrap_or_default();
                            json!({
                                "role": m.role.as_str(),
                                "content": text,
                                "tool_name": m.tool_name,
                                "tool_calls": m.tool_calls,
                                "reasoning": m.reasoning.or(m.reasoning_content),
                            })
                        })
                        .collect();
                    Some(DashboardHttpResponse::json(
                        200,
                        &json!({
                            "session_id": session_id,
                            "profile": prof_name,
                            "messages": items,
                        }),
                    ))
                }
                Err(e) => Some(DashboardHttpResponse::json(
                    500,
                    &json!({ "error": e.to_string() }),
                )),
            };
        }
        if !rest.contains('/') && method == "DELETE" {
            let (prof_name, db) = match state.open_profile_db(profile_param) {
                Ok(v) => v,
                Err(e) => {
                    return Some(DashboardHttpResponse::json(400, &json!({ "error": e })));
                }
            };
            return match db.archive_session(rest) {
                Ok(deleted) => Some(DashboardHttpResponse::json(
                    200,
                    &json!({ "deleted": deleted, "session_id": rest, "profile": prof_name }),
                )),
                Err(e) => Some(DashboardHttpResponse::json(
                    500,
                    &json!({ "error": e.to_string() }),
                )),
            };
        }
    }

    match (method, path) {
        ("GET", "/api/dashboard/profiles") => {
            let profiles = state.list_profiles();
            Some(DashboardHttpResponse::json(
                200,
                &json!({ "profiles": profiles }),
            ))
        }
        ("POST", "/api/dashboard/profiles") => {
            let Ok(val) = serde_json::from_slice::<Value>(body) else {
                return Some(DashboardHttpResponse::json(
                    400,
                    &json!({ "error": "invalid JSON" }),
                ));
            };
            let raw_name = val
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if raw_name.is_empty()
                || raw_name.eq_ignore_ascii_case("default")
                || !is_valid_profile_id(raw_name)
            {
                return Some(DashboardHttpResponse::json(
                    400,
                    &json!({ "error": "invalid profile name: use lowercase letters, digits, '-' or '_' (not 'default')" }),
                ));
            }
            let soul_md = val.get("soul_md").and_then(Value::as_str).unwrap_or("");
            if !soul_md.is_empty()
                && let Some(threat) = scan_memory_content(soul_md)
            {
                return Some(DashboardHttpResponse::json(
                    400,
                    &json!({ "error": format!("SOUL.md blocked by threat scan: {threat}") }),
                ));
            }
            let (_, prof_dir) = match state.resolve_profile_dir(Some(raw_name)) {
                Ok(v) => v,
                Err(e) => {
                    return Some(DashboardHttpResponse::json(400, &json!({ "error": e })));
                }
            };
            let prof_paths = HermesPaths::from_home(&prof_dir);
            if let Err(e) = std::fs::create_dir_all(prof_paths.memories_dir())
                .and_then(|_| std::fs::create_dir_all(prof_paths.skills_dir()))
                .and_then(|_| std::fs::create_dir_all(prof_paths.cron_dir()))
            {
                return Some(DashboardHttpResponse::json(
                    500,
                    &json!({ "error": format!("failed to create profile directories: {e}") }),
                ));
            }
            let mut cfg = HermesConfig::load(&prof_paths).unwrap_or_default();
            if let Some(model) = val
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                cfg.model.default = model.to_string();
            }
            if let Err(e) = cfg.save_to_path(&prof_paths.config_path()) {
                return Some(DashboardHttpResponse::json(
                    500,
                    &json!({ "error": format!("failed to save profile config.yaml: {e}") }),
                ));
            }
            if !soul_md.is_empty()
                && let Err(e) = atomic_write_text(&prof_paths.soul_md_path(), soul_md, ".soul.")
            {
                return Some(DashboardHttpResponse::json(
                    500,
                    &json!({ "error": format!("failed to save profile SOUL.md: {e}") }),
                ));
            }
            // Inherit root `.env` into new profile if it does not have one yet (so API keys work immediately).
            let root_env = HermesPaths::from_home(&state.home_dir).root().join(".env");
            if !prof_paths.env_path().exists()
                && root_env.is_file()
                && let Ok(env_text) = std::fs::read_to_string(&root_env)
            {
                let clean_env = env_text.strip_prefix('\u{FEFF}').unwrap_or(&env_text);
                let _ = atomic_write_text(&prof_paths.env_path(), clean_env, ".env.");
            }
            let info = DashboardState::inspect_profile_dir(raw_name, &prof_dir);
            Some(DashboardHttpResponse::json(
                201,
                &json!({ "ok": true, "profile": info }),
            ))
        }
        ("GET", "/api/dashboard/sessions") => {
            let (prof_name, db) = match state.open_profile_db(profile_param) {
                Ok(v) => v,
                Err(e) => {
                    return Some(DashboardHttpResponse::json(400, &json!({ "error": e })));
                }
            };
            match db.list_sessions(100, false) {
                Ok(rows) => {
                    let list: Vec<Value> = rows
                        .into_iter()
                        .map(|s| {
                            let snippet = session_first_snippet(&db, &s.id);
                            let title = s
                                .title
                                .clone()
                                .filter(|t| !t.trim().is_empty())
                                .unwrap_or_else(|| {
                                    if snippet.is_empty() {
                                        s.id.clone()
                                    } else {
                                        snippet.clone()
                                    }
                                });
                            json!({
                                "id": s.id,
                                "title": title,
                                "snippet": snippet,
                                "model": s.model,
                                "source": s.source,
                                "started_at": s.started_at,
                                "updated_at": s.ended_at.unwrap_or(s.started_at),
                                "message_count": s.message_count,
                            })
                        })
                        .collect();
                    Some(DashboardHttpResponse::json(
                        200,
                        &json!({ "profile": prof_name, "sessions": list }),
                    ))
                }
                Err(e) => Some(DashboardHttpResponse::json(
                    500,
                    &json!({ "error": e.to_string() }),
                )),
            }
        }
        ("POST", "/api/dashboard/sessions") => {
            let val = serde_json::from_slice::<Value>(body).unwrap_or_else(|_| json!({}));
            let effective_prof = val.get("profile").and_then(Value::as_str).or(profile_param);
            let (prof_name, db) = match state.open_profile_db(effective_prof) {
                Ok(v) => v,
                Err(e) => {
                    return Some(DashboardHttpResponse::json(400, &json!({ "error": e })));
                }
            };
            let session_id = val
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("web_{}", &Uuid::new_v4().simple().to_string()[..12]));
            let model = val.get("model").and_then(Value::as_str);
            match db.create_session(
                &session_id,
                "web_chat",
                Some("dashboard"),
                None,
                None,
                model,
                None,
                None,
            ) {
                Ok(()) => Some(DashboardHttpResponse::json(
                    201,
                    &json!({
                        "session_id": session_id,
                        "profile": prof_name,
                        "model": model,
                    }),
                )),
                Err(e) => Some(DashboardHttpResponse::json(
                    500,
                    &json!({ "error": e.to_string() }),
                )),
            }
        }
        ("GET", "/api/dashboard/budget") => {
            let prof = profile_param
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("default");
            Some(DashboardHttpResponse::json(
                200,
                &state.budget_observatory(prof),
            ))
        }
        ("GET", "/api/dashboard/router") => {
            let (prof_name, prof_dir) = match state.resolve_profile_dir(profile_param) {
                Ok(v) => v,
                Err(e) => {
                    return Some(DashboardHttpResponse::json(400, &json!({ "error": e })));
                }
            };
            let p = HermesPaths::from_home(&prof_dir);
            let cfg = HermesConfig::load(&p).unwrap_or_default();
            Some(DashboardHttpResponse::json(
                200,
                &json!({
                    "profile": prof_name,
                    "router": cfg.extensions.router,
                }),
            ))
        }
        ("PUT", "/api/dashboard/router") => {
            let Ok(val) = serde_json::from_slice::<Value>(body) else {
                return Some(DashboardHttpResponse::json(
                    400,
                    &json!({ "error": "invalid JSON" }),
                ));
            };
            let effective_prof = val.get("profile").and_then(Value::as_str).or(profile_param);
            let (prof_name, prof_dir) = match state.resolve_profile_dir(effective_prof) {
                Ok(v) => v,
                Err(e) => {
                    return Some(DashboardHttpResponse::json(400, &json!({ "error": e })));
                }
            };
            let p = HermesPaths::from_home(&prof_dir);
            let mut cfg = HermesConfig::load(&p).unwrap_or_default();
            if let Some(en) = val.get("enabled").and_then(Value::as_bool) {
                cfg.extensions.router.enabled = en;
            }
            let set_tier_opt =
                |key: &str, slot: &mut Option<hermes_types::config::RouterTierConfig>| {
                    if let Some(m) = val.get(key).and_then(Value::as_str) {
                        let trimmed = m.trim();
                        if trimmed.is_empty() {
                            *slot = None;
                        } else {
                            *slot = Some(hermes_types::config::RouterTierConfig {
                                model: trimmed.to_string(),
                                provider: slot.as_ref().and_then(|s| s.provider.clone()),
                                max_context_chars: slot.as_ref().and_then(|s| s.max_context_chars),
                            });
                        }
                    }
                };
            set_tier_opt("fast_model", &mut cfg.extensions.router.fast);
            set_tier_opt("balanced_model", &mut cfg.extensions.router.balanced);
            set_tier_opt("frontier_model", &mut cfg.extensions.router.frontier);
            if let Err(e) = cfg.save_to_path(&p.config_path()) {
                return Some(DashboardHttpResponse::json(
                    500,
                    &json!({ "error": format!("failed to save router config: {e}") }),
                ));
            }
            Some(DashboardHttpResponse::json(
                200,
                &json!({
                    "ok": true,
                    "profile": prof_name,
                    "router": cfg.extensions.router,
                }),
            ))
        }
        ("GET", "/api/dashboard/memory") => {
            let (prof_name, prof_dir) = match state.resolve_profile_dir(profile_param) {
                Ok(v) => v,
                Err(e) => {
                    return Some(DashboardHttpResponse::json(400, &json!({ "error": e })));
                }
            };
            if prof_name == "default" {
                let mem = state.memory.lock();
                let soul_content = std::fs::read_to_string(&state.soul_path).unwrap_or_default();
                Some(DashboardHttpResponse::json(
                    200,
                    &json!({
                        "profile": prof_name,
                        "memory_entries": mem.entries(MemoryTarget::Memory),
                        "user_entries": mem.entries(MemoryTarget::User),
                        "soul_content": soul_content,
                    }),
                ))
            } else {
                let p = HermesPaths::from_home(&prof_dir);
                let cfg = HermesConfig::load(&p).unwrap_or_default();
                let mut mem = MemoryStore::new(
                    p.memories_dir(),
                    cfg.memory.memory_char_limit,
                    cfg.memory.user_char_limit,
                );
                let _ = mem.load_from_disk();
                let soul_content = std::fs::read_to_string(p.soul_md_path()).unwrap_or_default();
                Some(DashboardHttpResponse::json(
                    200,
                    &json!({
                        "profile": prof_name,
                        "memory_entries": mem.entries(MemoryTarget::Memory),
                        "user_entries": mem.entries(MemoryTarget::User),
                        "soul_content": soul_content,
                    }),
                ))
            }
        }
        ("PUT", "/api/dashboard/memory") => {
            let Ok(val) = serde_json::from_slice::<Value>(body) else {
                return Some(DashboardHttpResponse::json(
                    400,
                    &json!({ "error": "invalid JSON" }),
                ));
            };
            let effective_prof = val.get("profile").and_then(Value::as_str).or(profile_param);
            let (prof_name, prof_dir) = match state.resolve_profile_dir(effective_prof) {
                Ok(v) => v,
                Err(e) => {
                    return Some(DashboardHttpResponse::json(400, &json!({ "error": e })));
                }
            };
            let target_str = val
                .get("target")
                .and_then(Value::as_str)
                .unwrap_or("memory");
            let content = val.get("content").and_then(Value::as_str).unwrap_or("");
            if let Some(threat) = scan_memory_content(content) {
                return Some(DashboardHttpResponse::json(
                    400,
                    &json!({ "error": format!("blocked by threat scan: {threat}") }),
                ));
            }
            let soul_path = if prof_name == "default" {
                state.soul_path.clone()
            } else {
                HermesPaths::from_home(&prof_dir).soul_md_path()
            };
            if target_str.eq_ignore_ascii_case("soul") {
                return match atomic_write_text(&soul_path, content, ".soul.") {
                    Ok(()) => Some(DashboardHttpResponse::json(
                        200,
                        &json!({ "ok": true, "profile": prof_name, "target": "soul", "soul_content": content }),
                    )),
                    Err(e) => Some(DashboardHttpResponse::json(
                        500,
                        &json!({ "error": e.to_string() }),
                    )),
                };
            }
            let target = match target_str {
                "user" => MemoryTarget::User,
                _ => MemoryTarget::Memory,
            };
            if prof_name == "default" {
                let mut mem = state.memory.lock();
                let existing = mem.entries(target).to_vec();
                let mut ops: Vec<MemoryOp> = existing
                    .into_iter()
                    .map(|old| MemoryOp::Remove { old_text: old })
                    .collect();
                for chunk in content
                    .split("\n§\n")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    ops.push(MemoryOp::Add {
                        content: chunk.to_string(),
                    });
                }
                match mem.apply_operations(target, &ops) {
                    Ok(res) => Some(DashboardHttpResponse::json(
                        200,
                        &json!({ "ok": true, "profile": prof_name, "entries": mem.entries(target), "result": format!("{res:?}") }),
                    )),
                    Err(e) => Some(DashboardHttpResponse::json(
                        400,
                        &json!({ "error": e.to_string() }),
                    )),
                }
            } else {
                let p = HermesPaths::from_home(&prof_dir);
                let cfg = HermesConfig::load(&p).unwrap_or_default();
                let mut mem = MemoryStore::new(
                    p.memories_dir(),
                    cfg.memory.memory_char_limit,
                    cfg.memory.user_char_limit,
                );
                let _ = mem.load_from_disk();
                let existing = mem.entries(target).to_vec();
                let mut ops: Vec<MemoryOp> = existing
                    .into_iter()
                    .map(|old| MemoryOp::Remove { old_text: old })
                    .collect();
                for chunk in content
                    .split("\n§\n")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    ops.push(MemoryOp::Add {
                        content: chunk.to_string(),
                    });
                }
                match mem.apply_operations(target, &ops) {
                    Ok(res) => Some(DashboardHttpResponse::json(
                        200,
                        &json!({ "ok": true, "profile": prof_name, "entries": mem.entries(target), "result": format!("{res:?}") }),
                    )),
                    Err(e) => Some(DashboardHttpResponse::json(
                        400,
                        &json!({ "error": e.to_string() }),
                    )),
                }
            }
        }
        ("GET", "/api/dashboard/skills") => {
            let (prof_name, prof_dir) = match state.resolve_profile_dir(profile_param) {
                Ok(v) => v,
                Err(e) => {
                    return Some(DashboardHttpResponse::json(400, &json!({ "error": e })));
                }
            };
            let skills_dir = if prof_name == "default" {
                state.skills_dir.clone()
            } else {
                HermesPaths::from_home(&prof_dir).skills_dir()
            };
            let roots = vec![SkillSearchRoot {
                tier: SkillTier::Local,
                path: skills_dir,
            }];
            let discovered = discover_skills(&roots).unwrap_or_default();
            let list: Vec<Value> = discovered
                .into_values()
                .map(|s| {
                    let content = std::fs::read_to_string(&s.skill_md_path).unwrap_or_default();
                    json!({
                        "name": s.name,
                        "description": s.description,
                        "path": s.skill_md_path,
                        "content": content,
                    })
                })
                .collect();
            Some(DashboardHttpResponse::json(
                200,
                &json!({ "profile": prof_name, "skills": list }),
            ))
        }
        ("PUT", "/api/dashboard/skills") => {
            let Ok(val) = serde_json::from_slice::<Value>(body) else {
                return Some(DashboardHttpResponse::json(
                    400,
                    &json!({ "error": "invalid JSON" }),
                ));
            };
            let effective_prof = val.get("profile").and_then(Value::as_str).or(profile_param);
            let (prof_name, prof_dir) = match state.resolve_profile_dir(effective_prof) {
                Ok(v) => v,
                Err(e) => {
                    return Some(DashboardHttpResponse::json(400, &json!({ "error": e })));
                }
            };
            let Some(name) = val
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|n| !n.is_empty() && !n.contains(['/', '\\', '.']))
            else {
                return Some(DashboardHttpResponse::json(
                    400,
                    &json!({ "error": "invalid skill name" }),
                ));
            };
            let content = val.get("content").and_then(Value::as_str).unwrap_or("");
            if let Some(threat) = scan_memory_content(content) {
                return Some(DashboardHttpResponse::json(
                    400,
                    &json!({ "error": format!("blocked by threat scan: {threat}") }),
                ));
            }
            let skills_dir = if prof_name == "default" {
                state.skills_dir.clone()
            } else {
                HermesPaths::from_home(&prof_dir).skills_dir()
            };
            let target = skills_dir.join(name).join("SKILL.md");
            match atomic_write_text(&target, content, ".skill.") {
                Ok(()) => Some(DashboardHttpResponse::json(
                    200,
                    &json!({ "ok": true, "profile": prof_name, "name": name, "path": target }),
                )),
                Err(e) => Some(DashboardHttpResponse::json(
                    500,
                    &json!({ "error": e.to_string() }),
                )),
            }
        }
        ("GET", "/api/dashboard/cron") => {
            let (prof_name, prof_dir) = match state.resolve_profile_dir(profile_param) {
                Ok(v) => v,
                Err(e) => {
                    return Some(DashboardHttpResponse::json(400, &json!({ "error": e })));
                }
            };
            if prof_name != "default" {
                return match read_profile_cron_jobs(&prof_dir) {
                    Ok(jobs) => Some(DashboardHttpResponse::json(
                        200,
                        &json!({ "profile": prof_name, "jobs": jobs }),
                    )),
                    Err(e) => Some(DashboardHttpResponse::json(500, &json!({ "error": e }))),
                };
            }
            let Some(ref store) = state.cron_store else {
                return Some(DashboardHttpResponse::json(
                    200,
                    &json!({ "profile": prof_name, "jobs": [] }),
                ));
            };
            match store.list_jobs().await {
                Ok(jobs) => Some(DashboardHttpResponse::json(
                    200,
                    &json!({ "profile": prof_name, "jobs": jobs }),
                )),
                Err(e) => Some(DashboardHttpResponse::json(
                    500,
                    &json!({ "error": e.to_string() }),
                )),
            }
        }
        ("POST", "/api/dashboard/cron") => {
            let Ok(val) = serde_json::from_slice::<Value>(body) else {
                return Some(DashboardHttpResponse::json(
                    400,
                    &json!({ "error": "invalid JSON" }),
                ));
            };
            let effective_prof = val.get("profile").and_then(Value::as_str).or(profile_param);
            let (prof_name, prof_dir) = match state.resolve_profile_dir(effective_prof) {
                Ok(v) => v,
                Err(e) => {
                    return Some(DashboardHttpResponse::json(400, &json!({ "error": e })));
                }
            };
            let id = val
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("job_{}", &Uuid::new_v4().simple().to_string()[..8]));
            let schedule = val
                .get("schedule")
                .and_then(Value::as_str)
                .unwrap_or("every 1h")
                .to_string();
            let prompt = val
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let record = CronJobRecord {
                id,
                name: val.get("name").and_then(Value::as_str).map(str::to_string),
                schedule,
                prompt,
                enabled: val.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                timezone: val
                    .get("timezone")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                deliver: val.get("deliver").cloned(),
                next_run_at: None,
                extra: BTreeMap::new(),
            };
            if prof_name != "default" {
                let mut jobs = read_profile_cron_jobs(&prof_dir).unwrap_or_default();
                jobs.retain(|j| j.id != record.id);
                jobs.push(record.clone());
                return match write_profile_cron_jobs(&prof_dir, &jobs) {
                    Ok(()) => Some(DashboardHttpResponse::json(
                        201,
                        &json!({ "profile": prof_name, "job": record }),
                    )),
                    Err(e) => Some(DashboardHttpResponse::json(500, &json!({ "error": e }))),
                };
            }
            let Some(ref store) = state.cron_store else {
                return Some(DashboardHttpResponse::json(
                    500,
                    &json!({ "error": "cron store not configured" }),
                ));
            };
            match store.upsert_job(record).await {
                Ok(saved) => Some(DashboardHttpResponse::json(
                    201,
                    &json!({ "profile": prof_name, "job": saved }),
                )),
                Err(e) => Some(DashboardHttpResponse::json(
                    500,
                    &json!({ "error": e.to_string() }),
                )),
            }
        }
        ("DELETE", "/api/dashboard/cron") => {
            let val = serde_json::from_slice::<Value>(body).unwrap_or_else(|_| json!({}));
            let effective_prof = val.get("profile").and_then(Value::as_str).or(profile_param);
            let (prof_name, prof_dir) = match state.resolve_profile_dir(effective_prof) {
                Ok(v) => v,
                Err(e) => {
                    return Some(DashboardHttpResponse::json(400, &json!({ "error": e })));
                }
            };
            let id = query
                .get("id")
                .map(String::as_str)
                .or_else(|| val.get("id").and_then(Value::as_str))
                .unwrap_or("");
            if prof_name != "default" {
                let mut jobs = read_profile_cron_jobs(&prof_dir).unwrap_or_default();
                let before = jobs.len();
                jobs.retain(|j| j.id != id);
                let deleted = jobs.len() < before;
                return match write_profile_cron_jobs(&prof_dir, &jobs) {
                    Ok(()) => Some(DashboardHttpResponse::json(
                        200,
                        &json!({ "profile": prof_name, "id": id, "deleted": deleted }),
                    )),
                    Err(e) => Some(DashboardHttpResponse::json(500, &json!({ "error": e }))),
                };
            }
            let Some(ref store) = state.cron_store else {
                return Some(DashboardHttpResponse::json(
                    500,
                    &json!({ "error": "cron store not configured" }),
                ));
            };
            match store.delete_job(id).await {
                Ok(deleted) => Some(DashboardHttpResponse::json(
                    200,
                    &json!({ "profile": prof_name, "id": id, "deleted": deleted }),
                )),
                Err(e) => Some(DashboardHttpResponse::json(
                    500,
                    &json!({ "error": e.to_string() }),
                )),
            }
        }
        ("GET", "/api/dashboard/mcp") => Some(pro::handle_mcp_get(state, profile_param)),
        ("PUT", "/api/dashboard/mcp") => Some(pro::handle_mcp_put(state, profile_param, body)),
        ("DELETE", "/api/dashboard/mcp") => {
            Some(pro::handle_mcp_delete(state, profile_param, query, body))
        }
        ("POST", "/api/dashboard/mcp/test") => {
            Some(pro::handle_mcp_test(state, profile_param, body).await)
        }
        ("GET", "/api/dashboard/settings") => Some(pro::handle_settings_get(state, profile_param)),
        ("PUT", "/api/dashboard/settings") => {
            Some(pro::handle_settings_put(state, profile_param, body))
        }
        ("GET", "/api/dashboard/backup") => Some(pro::handle_backup_get(state, profile_param)),
        ("GET", "/api/dashboard/kanban") => {
            Some(workspace::handle_kanban_get(state, profile_param))
        }
        ("POST", "/api/dashboard/kanban") => {
            Some(workspace::handle_kanban_post(state, profile_param, body))
        }
        ("PUT", "/api/dashboard/kanban") => {
            Some(workspace::handle_kanban_put(state, profile_param, body))
        }
        ("POST", "/api/dashboard/kanban/comment") => {
            Some(workspace::handle_kanban_comment(state, profile_param, body))
        }
        ("DELETE", "/api/dashboard/kanban") => Some(workspace::handle_kanban_delete(
            state,
            profile_param,
            query,
            body,
        )),
        ("GET", "/api/dashboard/files") => Some(workspace::handle_files_list(state, query)),
        ("GET", "/api/dashboard/files/read") => Some(workspace::handle_files_read(state, query)),
        ("PUT", "/api/dashboard/files/write") => Some(workspace::handle_files_write(state, body)),
        ("GET", "/api/dashboard/files/download") => {
            Some(workspace::handle_files_download(state, query))
        }
        ("GET", "/api/dashboard/approvals") => Some(DashboardHttpResponse::json(
            200,
            &json!({
                "pending": state.approvals.list_pending(),
                "all": state.approvals.list_all(),
            }),
        )),
        ("POST", "/api/dashboard/approvals") => {
            let Ok(val) = serde_json::from_slice::<Value>(body) else {
                return Some(DashboardHttpResponse::json(
                    400,
                    &json!({ "error": "invalid JSON" }),
                ));
            };
            let req_id = val.get("request_id").and_then(Value::as_str).unwrap_or("");
            let decision = val.get("decision").and_then(Value::as_str).unwrap_or("");
            match state.approvals.resolve(req_id, decision) {
                Ok(resolved) => Some(DashboardHttpResponse::json(
                    200,
                    &json!({ "ok": true, "approval": resolved }),
                )),
                Err(e) => Some(DashboardHttpResponse::json(400, &json!({ "error": e }))),
            }
        }
        _ => Some(DashboardHttpResponse::json(
            404,
            &json!({ "error": "unknown dashboard endpoint" }),
        )),
    }
}
