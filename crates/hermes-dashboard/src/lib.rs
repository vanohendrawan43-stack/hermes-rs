//! Embedded single-binary Web Dashboard, live SSE telemetry hub, `ext_budget_ledger`
//! observatory, and visual control APIs for `hermes-rs` (Fase 11).

pub mod approvals;
pub mod telemetry;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use hermes_memory::budget::{BudgetGuard, ensure_budget_ledger_schema};
use hermes_memory::files::{MemoryOp, MemoryStore, MemoryTarget, scan_memory_content};
use hermes_memory::fs_utils::atomic_write_text;
use hermes_memory::skills::{SkillSearchRoot, SkillTier, discover_skills};
use hermes_memory::sqlite::SessionDb;
use hermes_types::config::BudgetConfig;
use hermes_types::traits::{BudgetChecker, CronJobRecord, CronStore};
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
    pub body: Vec<u8>,
}

impl DashboardHttpResponse {
    pub fn json(status: u16, value: &Value) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: value.to_string().into_bytes(),
        }
    }

    pub fn html(html: &str) -> Self {
        Self {
            status: 200,
            content_type: "text/html; charset=utf-8",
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
    pub cron_store: Option<Arc<dyn CronStore>>,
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
        let soul_path = skills_dir
            .parent()
            .map(|p| p.join("SOUL.md"))
            .unwrap_or_else(|| PathBuf::from("SOUL.md"));
        Self {
            db,
            budget_config,
            memory,
            skills_dir,
            soul_path,
            cron_store,
            telemetry,
            approvals,
        }
    }

    pub fn with_soul_path(mut self, path: PathBuf) -> Self {
        self.soul_path = path;
        self
    }

    /// Aggregate daily, monthly, per-model, and per-session spend from `ext_budget_ledger`.
    pub fn budget_observatory(&self, profile: &str) -> Value {
        let snap = BudgetGuard::new(Arc::clone(&self.db), self.budget_config.clone())
            .ok()
            .map(|g| g.snapshot(None, profile));

        let breakdown = self.db.with_read(|conn| {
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
        json!({
            "snapshot": snap,
            "by_model": by_model,
            "by_session": by_session,
        })
    }
}

/// Route non-SSE `/dashboard` and `/api/dashboard/*` HTTP requests.
/// Returns `None` if `path` does not belong to the dashboard.
pub async fn handle_dashboard_http(
    state: &DashboardState,
    method: &str,
    path: &str,
    body: &[u8],
) -> Option<DashboardHttpResponse> {
    if method == "GET" && (path == "/dashboard" || path == "/dashboard/") {
        return Some(DashboardHttpResponse::html(DASHBOARD_HTML));
    }
    if !path.starts_with("/api/dashboard/") {
        return None;
    }

    match (method, path) {
        ("GET", "/api/dashboard/budget") => Some(DashboardHttpResponse::json(
            200,
            &state.budget_observatory("default"),
        )),
        ("GET", "/api/dashboard/memory") => {
            let mem = state.memory.lock();
            let soul_content = std::fs::read_to_string(&state.soul_path).unwrap_or_default();
            Some(DashboardHttpResponse::json(
                200,
                &json!({
                    "memory_entries": mem.entries(MemoryTarget::Memory),
                    "user_entries": mem.entries(MemoryTarget::User),
                    "soul_content": soul_content,
                }),
            ))
        }
        ("PUT", "/api/dashboard/memory") => {
            let Ok(val) = serde_json::from_slice::<Value>(body) else {
                return Some(DashboardHttpResponse::json(
                    400,
                    &json!({ "error": "invalid JSON" }),
                ));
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
            if target_str.eq_ignore_ascii_case("soul") {
                return match atomic_write_text(&state.soul_path, content, ".soul.") {
                    Ok(()) => Some(DashboardHttpResponse::json(
                        200,
                        &json!({ "ok": true, "target": "soul", "soul_content": content }),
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
                    &json!({ "ok": true, "entries": mem.entries(target), "result": format!("{res:?}") }),
                )),
                Err(e) => Some(DashboardHttpResponse::json(
                    400,
                    &json!({ "error": e.to_string() }),
                )),
            }
        }
        ("GET", "/api/dashboard/skills") => {
            let roots = vec![SkillSearchRoot {
                tier: SkillTier::Local,
                path: state.skills_dir.clone(),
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
            Some(DashboardHttpResponse::json(200, &json!({ "skills": list })))
        }
        ("PUT", "/api/dashboard/skills") => {
            let Ok(val) = serde_json::from_slice::<Value>(body) else {
                return Some(DashboardHttpResponse::json(
                    400,
                    &json!({ "error": "invalid JSON" }),
                ));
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
            let target = state.skills_dir.join(name).join("SKILL.md");
            match atomic_write_text(&target, content, ".skill.") {
                Ok(()) => Some(DashboardHttpResponse::json(
                    200,
                    &json!({ "ok": true, "name": name, "path": target }),
                )),
                Err(e) => Some(DashboardHttpResponse::json(
                    500,
                    &json!({ "error": e.to_string() }),
                )),
            }
        }
        ("GET", "/api/dashboard/cron") => {
            let Some(ref store) = state.cron_store else {
                return Some(DashboardHttpResponse::json(200, &json!({ "jobs": [] })));
            };
            match store.list_jobs().await {
                Ok(jobs) => Some(DashboardHttpResponse::json(200, &json!({ "jobs": jobs }))),
                Err(e) => Some(DashboardHttpResponse::json(
                    500,
                    &json!({ "error": e.to_string() }),
                )),
            }
        }
        ("POST", "/api/dashboard/cron") => {
            let Some(ref store) = state.cron_store else {
                return Some(DashboardHttpResponse::json(
                    500,
                    &json!({ "error": "cron store not configured" }),
                ));
            };
            let Ok(val) = serde_json::from_slice::<Value>(body) else {
                return Some(DashboardHttpResponse::json(
                    400,
                    &json!({ "error": "invalid JSON" }),
                ));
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
            match store.upsert_job(record).await {
                Ok(saved) => Some(DashboardHttpResponse::json(201, &json!({ "job": saved }))),
                Err(e) => Some(DashboardHttpResponse::json(
                    500,
                    &json!({ "error": e.to_string() }),
                )),
            }
        }
        ("DELETE", "/api/dashboard/cron") => {
            let Some(ref store) = state.cron_store else {
                return Some(DashboardHttpResponse::json(
                    500,
                    &json!({ "error": "cron store not configured" }),
                ));
            };
            let Ok(val) = serde_json::from_slice::<Value>(body) else {
                return Some(DashboardHttpResponse::json(
                    400,
                    &json!({ "error": "invalid JSON" }),
                ));
            };
            let id = val.get("id").and_then(Value::as_str).unwrap_or("");
            match store.delete_job(id).await {
                Ok(deleted) => Some(DashboardHttpResponse::json(
                    200,
                    &json!({ "id": id, "deleted": deleted }),
                )),
                Err(e) => Some(DashboardHttpResponse::json(
                    500,
                    &json!({ "error": e.to_string() }),
                )),
            }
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
