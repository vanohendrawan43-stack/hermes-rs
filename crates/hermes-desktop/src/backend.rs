//! Non-blocking background Tokio runtime worker bridging the 60 FPS `egui` UI
//! directly in-process to `hermes-core::AIAgent`, `hermes-cli::agent_factory`,
//! `hermes-memory`, `hermes-dashboard`, `kanban_core`, and `files_core`.

#![cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use hermes_cli::agent_factory::{
    ApprovalNotifyCallback, LiveMcpConnectionTester, ProductionAgentOptions,
    build_production_agent_sync,
};
use hermes_core::agent::{AIAgent, TurnEvent};
use hermes_core::interrupt::InterruptController;
use hermes_dashboard::approvals::PendingApproval;
use hermes_dashboard::telemetry::TelemetryEvent;
use hermes_dashboard::{DashboardState, handle_dashboard_http_with_query};
use hermes_gateway::cron::store::FileCronStore;
use hermes_memory::budget::DailyBudgetPoint;
use hermes_memory::files::MemoryStore;
use hermes_memory::sqlite::SessionDb;
use hermes_tools::mcp::McpManager;
use hermes_types::config::{HermesConfig, RouterConfig};
use hermes_types::paths::HermesPaths;
use hermes_types::redaction::log_stderr;
use hermes_types::traits::{CronJobRecord, CronStore, TelemetrySink};
use hermes_types::wire::{ContentPart, ImageUrl, MessageContent, Role};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use uuid::Uuid;

use crate::files_core::{self, ReadWorkspaceFile, WorkspaceEntry};
use crate::kanban_core::{self, KanbanTask};

#[derive(Debug, Clone)]
pub struct PendingChatAttachment {
    pub path: PathBuf,
    pub name: String,
    pub is_image: bool,
}

#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub message_count: i64,
}

#[derive(Debug, Clone)]
pub struct LoadedChatMessage {
    pub role: String,
    pub content: String,
    pub reasoning: String,
}

#[derive(Debug, Clone)]
pub struct SkillItem {
    pub name: String,
    pub description: String,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct McpServerRow {
    pub name: String,
    pub enabled: bool,
    pub transport: String,
    pub command: String,
    pub args: String,
    pub url: String,
    pub deferred: bool,
    pub has_bearer_token: bool,
}

#[derive(Debug, Clone)]
pub struct EnvPreviewRow {
    pub key: String,
    pub is_set: bool,
    pub masked_preview: String,
}

#[derive(Debug, Clone)]
pub struct ProfileInfo {
    pub name: String,
    pub model: String,
}

#[derive(Debug, Clone, Default)]
pub struct BudgetDashboardData {
    pub daily_spend: f64,
    pub monthly_spend: f64,
    pub total_calls: usize,
    pub daily_series: Vec<DailyBudgetPoint>,
    pub by_model: Vec<(String, f64, i64)>,
    pub raw_json: String,
}

#[derive(Debug, Clone)]
pub struct SettingsData {
    pub model_default: String,
    pub model_provider: String,
    pub max_spawn_depth: usize,
    pub max_concurrent_children: usize,
    pub semantic_enabled: bool,
    pub os_sandbox_enabled: bool,
    pub budget_enabled: bool,
    pub daily_limit: String,
    pub monthly_limit: String,
    pub session_limit: String,
    pub env_entries: Vec<EnvPreviewRow>,
}

/// Commands sent from the `egui` UI thread to the background Tokio worker.
pub enum UiCommand {
    RefreshAll,
    SwitchProfile(String),
    CreateProfile {
        name: String,
        model: String,
        soul_md: String,
    },
    NewSession,
    SelectSession(String),
    DeleteSession(String),
    RefreshSessions,
    SendMessage {
        text: String,
        attachments: Vec<PendingChatAttachment>,
    },
    StopTurn,
    // Kanban
    RefreshKanban,
    KanbanCreate {
        title: String,
        description: String,
        status: String,
        priority: String,
        labels: Vec<String>,
    },
    KanbanUpdate {
        id: String,
        title: Option<String>,
        description: Option<String>,
        status: Option<String>,
        priority: Option<String>,
        labels: Option<Vec<String>>,
    },
    KanbanComment {
        id: String,
        body: String,
    },
    KanbanDelete(String),
    // Workspace Files
    ListFiles(String),
    ReadFile(String),
    WriteFile {
        rel_path: String,
        content: String,
    },
    // Memory & Skills
    LoadMemory,
    SaveMemory {
        target: String,
        content: String,
    },
    LoadSkills,
    SaveSkill {
        name: String,
        content: String,
    },
    // Operations
    LoadBudgetAndRouter,
    SaveRouter {
        enabled: bool,
        fast: String,
        balanced: String,
        frontier: String,
    },
    LoadCronAndApprovals,
    CreateCron {
        name: String,
        schedule: String,
        prompt: String,
    },
    DeleteCron(String),
    ResolveApproval {
        request_id: String,
        decision: String,
    },
    LoadMcp,
    SaveMcp {
        name: String,
        transport: String,
        command: String,
        args: Vec<String>,
        url: String,
        bearer_token: String,
        enabled: bool,
        deferred: bool,
    },
    DeleteMcp(String),
    TestMcp(String),
    LoadSettings,
    SaveSettings {
        model_default: String,
        model_provider: String,
        max_spawn_depth: usize,
        max_concurrent_children: usize,
        semantic_enabled: bool,
        os_sandbox_enabled: bool,
        budget_enabled: bool,
        daily_limit: Option<f64>,
        monthly_limit: Option<f64>,
        session_limit: Option<f64>,
    },
    SaveEnvKey {
        key: String,
        value: String,
        delete: bool,
    },
    ExportBackup(PathBuf),
}

/// Events streamed back from the Tokio worker to the `egui` UI thread.
pub enum BackendEvent {
    Toast {
        message: String,
        is_error: bool,
    },
    ProfilesLoaded {
        active_profile: String,
        profiles: Vec<ProfileInfo>,
        active_model: String,
        workspace_dir: PathBuf,
        mcp_count: usize,
        router_enabled: bool,
    },
    SessionsLoaded(Vec<SessionSummary>),
    SessionSelected {
        session_id: String,
        messages: Vec<LoadedChatMessage>,
    },
    TurnEvent {
        session_id: String,
        event: TurnEvent,
    },
    TurnCompleted {
        session_id: String,
    },
    ApprovalsUpdated(Vec<PendingApproval>),
    KanbanLoaded(Vec<KanbanTask>),
    FilesListed {
        rel_dir: String,
        entries: Vec<WorkspaceEntry>,
        workspace_root: PathBuf,
    },
    FileRead(ReadWorkspaceFile),
    MemoryLoaded {
        soul: String,
        memory: String,
        user: String,
    },
    SkillsLoaded(Vec<SkillItem>),
    BudgetAndRouterLoaded {
        budget: BudgetDashboardData,
        router: RouterConfig,
    },
    CronAndApprovalsLoaded {
        jobs: Vec<CronJobRecord>,
        approvals: Vec<PendingApproval>,
    },
    McpLoaded(Vec<McpServerRow>),
    McpTestResult {
        name: String,
        ok: bool,
        tools: Vec<String>,
        error: Option<String>,
    },
    SettingsLoaded(SettingsData),
    TelemetryEvent(TelemetryEvent),
}

pub struct BackendBridge {
    pub cmd_tx: UnboundedSender<UiCommand>,
    pub ev_rx: UnboundedReceiver<BackendEvent>,
}

pub fn spawn_backend_worker(
    ctx: egui::Context,
    root_paths: HermesPaths,
    initial_profile: String,
    workspace_override: Option<PathBuf>,
    model_override: Option<String>,
) -> BackendBridge {
    let (cmd_tx, mut cmd_rx) = unbounded_channel::<UiCommand>();
    let (ev_tx, ev_rx) = unbounded_channel::<BackendEvent>();

    std::thread::Builder::new()
        .name("hermes-desktop-tokio".to_string())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()
            else {
                return;
            };
            rt.block_on(async move {
                let mut worker = WorkerState::new(
                    ctx,
                    ev_tx,
                    root_paths,
                    initial_profile,
                    workspace_override,
                    model_override,
                );
                worker.refresh_all().await;

                while let Some(cmd) = cmd_rx.recv().await {
                    worker.handle_command(cmd).await;
                }
            });
        })
        .ok();

    BackendBridge { cmd_tx, ev_rx }
}

struct WorkerState {
    ctx: egui::Context,
    ev_tx: UnboundedSender<BackendEvent>,
    root_paths: HermesPaths,
    active_profile: String,
    workspace_override: Option<PathBuf>,
    model_override: Option<String>,
    active_session_id: String,
    dash: Arc<DashboardState>,
    shared_mcp: Option<Arc<McpManager>>,
    cached_agent: Option<Arc<tokio::sync::Mutex<AIAgent>>>,
    active_interrupts: Option<Arc<InterruptController>>,
}

impl WorkerState {
    fn new(
        ctx: egui::Context,
        ev_tx: UnboundedSender<BackendEvent>,
        root_paths: HermesPaths,
        initial_profile: String,
        workspace_override: Option<PathBuf>,
        model_override: Option<String>,
    ) -> Self {
        let root = root_paths.root();
        let dash = build_dashboard_state(&root, workspace_override.clone());

        // Forward live telemetry events from DashboardTelemetryHub to egui!
        let mut tele_rx = dash.telemetry.subscribe();
        let tx_tele = ev_tx.clone();
        let ctx_tele = ctx.clone();
        tokio::spawn(async move {
            loop {
                match tele_rx.recv().await {
                    Ok(ev) => {
                        let _ = tx_tele.send(BackendEvent::TelemetryEvent(ev));
                        ctx_tele.request_repaint();
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        let sid = format!("desk_{}", &Uuid::new_v4().simple().to_string()[..10]);
        Self {
            ctx,
            ev_tx,
            root_paths: HermesPaths::from_home(root),
            active_profile: initial_profile,
            workspace_override,
            model_override,
            active_session_id: sid,
            dash,
            shared_mcp: None,
            cached_agent: None,
            active_interrupts: None,
        }
    }

    fn emit(&self, ev: BackendEvent) {
        let _ = self.ev_tx.send(ev);
        self.ctx.request_repaint();
    }

    fn toast(&self, msg: impl Into<String>, is_error: bool) {
        self.emit(BackendEvent::Toast {
            message: msg.into(),
            is_error,
        });
    }

    fn profile_dir(&self) -> PathBuf {
        self.dash
            .resolve_profile_dir(Some(&self.active_profile))
            .map(|(_, p)| p)
            .unwrap_or_else(|_| self.root_paths.home().to_path_buf())
    }

    fn profile_paths(&self) -> HermesPaths {
        HermesPaths::from_home(self.profile_dir())
    }

    fn effective_workspace_dir(&self) -> PathBuf {
        if let Some(ref ov) = self.workspace_override {
            return ov.clone();
        }
        let prof_paths = self.profile_paths();
        let dotenv = self.merged_dotenv(&prof_paths);
        if let Some(w) = hermes_cli::lookup_env_key("HERMES_WORKSPACE_DIR", &dotenv) {
            let p = PathBuf::from(w);
            if p.is_dir() {
                return p;
            }
        }
        let cfg = HermesConfig::load(&prof_paths).unwrap_or_default();
        if let Some(ref cwd) = cfg.terminal.cwd {
            let p = PathBuf::from(cwd);
            if p.is_dir() {
                return p;
            }
        }
        prof_paths.home().to_path_buf()
    }

    fn merged_dotenv(&self, prof_paths: &HermesPaths) -> BTreeMap<String, String> {
        let mut map = hermes_cli::merged_env_map(&self.root_paths);
        if prof_paths.home() != self.root_paths.home() {
            for (k, v) in hermes_cli::merged_env_map(prof_paths) {
                map.insert(k, v);
            }
        }
        map
    }

    async fn stop_and_invalidate_agent(&mut self, reset_mcp: bool) {
        if let Some(ref intr) = self.active_interrupts {
            intr.interrupt(Some("desktop:session_switch"), false).await;
        }
        self.cached_agent = None;
        self.active_interrupts = None;
        if reset_mcp {
            self.shared_mcp = None;
        }
    }

    fn prof_query(&self) -> BTreeMap<String, String> {
        let mut q = BTreeMap::new();
        q.insert("profile".to_string(), self.active_profile.clone());
        q
    }

    async fn refresh_all(&mut self) {
        self.emit_profiles_and_status();
        self.load_sessions().await;
        self.load_kanban();
        self.load_files("");
        self.load_memory().await;
        self.load_skills().await;
        self.load_budget_and_router().await;
        self.load_cron_and_approvals().await;
        self.load_mcp().await;
        self.load_settings().await;
    }

    fn emit_profiles_and_status(&self) {
        let prof_vals = self.dash.list_profiles();
        let profiles: Vec<ProfileInfo> = prof_vals
            .into_iter()
            .map(|v| ProfileInfo {
                name: v["name"].as_str().unwrap_or("default").to_string(),
                model: v["model"].as_str().unwrap_or("").to_string(),
            })
            .collect();
        let prof_paths = self.profile_paths();
        let cfg = HermesConfig::load(&prof_paths).unwrap_or_default();
        let active_model = self
            .model_override
            .clone()
            .unwrap_or_else(|| cfg.model.default.clone());
        self.emit(BackendEvent::ProfilesLoaded {
            active_profile: self.active_profile.clone(),
            profiles,
            active_model,
            workspace_dir: self.effective_workspace_dir(),
            mcp_count: cfg.mcp_servers.len(),
            router_enabled: cfg.extensions.router.enabled,
        });
    }

    async fn load_sessions(&self) {
        let resp = handle_dashboard_http_with_query(
            &self.dash,
            "GET",
            "/api/dashboard/sessions",
            &self.prof_query(),
            &[],
        )
        .await;
        if let Some(r) = resp
            && let Ok(val) = serde_json::from_slice::<Value>(&r.body)
            && let Some(arr) = val["sessions"].as_array()
        {
            let list = arr
                .iter()
                .map(|s| SessionSummary {
                    id: s["id"].as_str().unwrap_or("").to_string(),
                    title: s["title"].as_str().unwrap_or("Untitled").to_string(),
                    message_count: s["message_count"].as_i64().unwrap_or(0),
                })
                .collect();
            self.emit(BackendEvent::SessionsLoaded(list));
        }
    }

    fn load_kanban(&self) {
        let tasks = kanban_core::list_tasks_sorted(&self.profile_dir());
        self.emit(BackendEvent::KanbanLoaded(tasks));
    }

    fn load_files(&self, rel_dir: &str) {
        let root = self.effective_workspace_dir();
        match files_core::list_workspace_dir(&root, rel_dir) {
            Ok((norm, entries)) => self.emit(BackendEvent::FilesListed {
                rel_dir: norm,
                entries,
                workspace_root: root,
            }),
            Err(e) => self.toast(format!("Files error: {e}"), true),
        }
    }

    async fn load_memory(&self) {
        if let Some(r) = handle_dashboard_http_with_query(
            &self.dash,
            "GET",
            "/api/dashboard/memory",
            &self.prof_query(),
            &[],
        )
        .await
            && let Ok(v) = serde_json::from_slice::<Value>(&r.body)
        {
            let join_arr = |k: &str| {
                v[k].as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("\n§\n")
                    })
                    .unwrap_or_default()
            };
            self.emit(BackendEvent::MemoryLoaded {
                soul: v["soul_content"].as_str().unwrap_or("").to_string(),
                memory: join_arr("memory_entries"),
                user: join_arr("user_entries"),
            });
        }
    }

    async fn load_skills(&self) {
        if let Some(r) = handle_dashboard_http_with_query(
            &self.dash,
            "GET",
            "/api/dashboard/skills",
            &self.prof_query(),
            &[],
        )
        .await
            && let Ok(v) = serde_json::from_slice::<Value>(&r.body)
            && let Some(arr) = v["skills"].as_array()
        {
            let items = arr
                .iter()
                .map(|s| SkillItem {
                    name: s["name"].as_str().unwrap_or("").to_string(),
                    description: s["description"].as_str().unwrap_or("").to_string(),
                    content: s["content"].as_str().unwrap_or("").to_string(),
                })
                .collect();
            self.emit(BackendEvent::SkillsLoaded(items));
        }
    }

    async fn load_budget_and_router(&self) {
        let q = self.prof_query();
        let mut bdata = BudgetDashboardData::default();
        if let Some(r) =
            handle_dashboard_http_with_query(&self.dash, "GET", "/api/dashboard/budget", &q, &[])
                .await
            && let Ok(v) = serde_json::from_slice::<Value>(&r.body)
        {
            bdata.daily_spend = v["snapshot"]["daily_spend_usd"].as_f64().unwrap_or(0.0);
            bdata.monthly_spend = v["snapshot"]["monthly_spend_usd"].as_f64().unwrap_or(0.0);
            bdata.total_calls = v["snapshot"]["total_calls"].as_u64().unwrap_or(0) as usize;
            if let Some(arr) = v.get("daily_series") {
                bdata.daily_series = serde_json::from_value(arr.clone()).unwrap_or_default();
            }
            if let Some(obj) = v["by_model"].as_object() {
                for (m, stats) in obj {
                    let tokens = stats["input_tokens"].as_i64().unwrap_or(0)
                        + stats["output_tokens"].as_i64().unwrap_or(0);
                    bdata.by_model.push((
                        m.clone(),
                        stats["cost_usd"].as_f64().unwrap_or(0.0),
                        tokens,
                    ));
                }
            }
            bdata.raw_json = serde_json::to_string_pretty(&v).unwrap_or_default();
        }
        let mut router = RouterConfig::default();
        if let Some(r) =
            handle_dashboard_http_with_query(&self.dash, "GET", "/api/dashboard/router", &q, &[])
                .await
            && let Ok(v) = serde_json::from_slice::<Value>(&r.body)
            && let Some(rc) = v.get("router")
        {
            router = serde_json::from_value(rc.clone()).unwrap_or_default();
        }
        self.emit(BackendEvent::BudgetAndRouterLoaded {
            budget: bdata,
            router,
        });
    }

    async fn load_cron_and_approvals(&self) {
        let mut jobs = Vec::new();
        if let Some(r) = handle_dashboard_http_with_query(
            &self.dash,
            "GET",
            "/api/dashboard/cron",
            &self.prof_query(),
            &[],
        )
        .await
            && let Ok(v) = serde_json::from_slice::<Value>(&r.body)
            && let Some(j) = v.get("jobs")
        {
            jobs = serde_json::from_value(j.clone()).unwrap_or_default();
        }
        let approvals = self.dash.approvals.list_pending();
        self.emit(BackendEvent::CronAndApprovalsLoaded { jobs, approvals });
    }

    async fn load_mcp(&self) {
        if let Some(r) = handle_dashboard_http_with_query(
            &self.dash,
            "GET",
            "/api/dashboard/mcp",
            &self.prof_query(),
            &[],
        )
        .await
            && let Ok(v) = serde_json::from_slice::<Value>(&r.body)
            && let Some(arr) = v["servers"].as_array()
        {
            let rows = arr
                .iter()
                .map(|s| McpServerRow {
                    name: s["name"].as_str().unwrap_or("").to_string(),
                    enabled: s["enabled"].as_bool().unwrap_or(true),
                    transport: s["transport"].as_str().unwrap_or("stdio").to_string(),
                    command: s["command"].as_str().unwrap_or("").to_string(),
                    args: s["args"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .unwrap_or_default(),
                    url: s["url"].as_str().unwrap_or("").to_string(),
                    deferred: s["deferred"].as_bool().unwrap_or(false),
                    has_bearer_token: s["has_bearer_token"].as_bool().unwrap_or(false),
                })
                .collect();
            self.emit(BackendEvent::McpLoaded(rows));
        }
    }

    async fn load_settings(&self) {
        if let Some(r) = handle_dashboard_http_with_query(
            &self.dash,
            "GET",
            "/api/dashboard/settings",
            &self.prof_query(),
            &[],
        )
        .await
            && let Ok(v) = serde_json::from_slice::<Value>(&r.body)
        {
            let s = &v["settings"];
            let b = &s["budget"];
            let env_entries = v["env_entries"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|e| EnvPreviewRow {
                            key: e["key"].as_str().unwrap_or("").to_string(),
                            is_set: e["is_set"].as_bool().unwrap_or(false),
                            masked_preview: e["masked_preview"].as_str().unwrap_or("").to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            let opt_f64 = |val: &Value| val.as_f64().map(|n| format!("{n}")).unwrap_or_default();
            self.emit(BackendEvent::SettingsLoaded(SettingsData {
                model_default: s["model_default"].as_str().unwrap_or("").to_string(),
                model_provider: s["model_provider"].as_str().unwrap_or("").to_string(),
                max_spawn_depth: s["delegation_max_spawn_depth"].as_u64().unwrap_or(1) as usize,
                max_concurrent_children: s["delegation_max_concurrent_children"]
                    .as_u64()
                    .unwrap_or(10) as usize,
                semantic_enabled: s["semantic_enabled"].as_bool().unwrap_or(false),
                os_sandbox_enabled: s["os_sandbox_enabled"].as_bool().unwrap_or(false),
                budget_enabled: b["enabled"].as_bool().unwrap_or(false),
                daily_limit: opt_f64(&b["daily_limit_usd"]),
                monthly_limit: opt_f64(&b["monthly_limit_usd"]),
                session_limit: opt_f64(&b["per_session_limit_usd"]),
                env_entries,
            }));
        }
    }

    async fn ensure_shared_mcp(&mut self, cfg: &HermesConfig) -> Option<Arc<McpManager>> {
        if self.shared_mcp.is_some() {
            return self.shared_mcp.clone();
        }
        let has_enabled = cfg.mcp_servers.values().any(|s| s.enabled);
        if !has_enabled {
            return None;
        }
        let mgr = Arc::new(McpManager::new());
        for (srv_name, srv_cfg) in &cfg.mcp_servers {
            if !srv_cfg.enabled {
                continue;
            }
            mgr.add_server(srv_name.clone(), srv_cfg.clone());
            match tokio::time::timeout(
                std::time::Duration::from_secs(8),
                mgr.connect_server(srv_name),
            )
            .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => log_stderr(
                    "WARN",
                    "desktop.mcp",
                    &format!("failed to connect MCP server '{srv_name}': {e}"),
                ),
                Err(_) => log_stderr(
                    "WARN",
                    "desktop.mcp",
                    &format!("MCP server '{srv_name}' connection timed out after 8s"),
                ),
            }
        }
        self.shared_mcp = Some(Arc::clone(&mgr));
        Some(mgr)
    }

    async fn ensure_agent(&mut self) -> Result<Arc<tokio::sync::Mutex<AIAgent>>, String> {
        if let Some(ref existing) = self.cached_agent {
            return Ok(Arc::clone(existing));
        }
        let prof_paths = self.profile_paths();
        let cfg = HermesConfig::load(&prof_paths).map_err(|e| e.to_string())?;
        let mut dotenv = self.merged_dotenv(&prof_paths);
        // Propagate effective workspace dir (`--workspace` / `terminal.cwd` / `HERMES_WORKSPACE_DIR`)
        // so agent file/terminal tools run in the active workspace instead of the `.exe` dir (DESK-06).
        let ws = self.effective_workspace_dir();
        if ws.is_dir() {
            dotenv.insert(
                "HERMES_WORKSPACE_DIR".to_string(),
                ws.to_string_lossy().to_string(),
            );
        }
        let shared_mcp = self.ensure_shared_mcp(&cfg).await;
        let tele: Arc<dyn TelemetrySink> =
            Arc::clone(&self.dash.telemetry) as Arc<dyn TelemetrySink>;
        let dash_for_notify = Arc::clone(&self.dash);
        let ev_tx_notify = self.ev_tx.clone();
        let ctx_notify = self.ctx.clone();
        let approval_notifier: ApprovalNotifyCallback = Arc::new(move |_req_id, cmd, reason| {
            let pending = dash_for_notify.approvals.list_pending();
            let _ = ev_tx_notify.send(BackendEvent::ApprovalsUpdated(pending));
            let _ = ev_tx_notify.send(BackendEvent::Toast {
                message: format!("Approval needed ({reason}): {cmd}"),
                is_error: false,
            });
            ctx_notify.request_repaint();
        });
        let built = build_production_agent_sync(ProductionAgentOptions {
            paths: prof_paths,
            cfg,
            dotenv,
            platform: "desktop".to_string(),
            session_id: Some(self.active_session_id.clone()),
            model_override: self.model_override.clone(),
            provider_override: None,
            base_url_override: None,
            reasoning_override: None,
            enabled_toolsets: vec!["hermes-cli".to_string()],
            yolo: false,
            telemetry: Some(tele),
            approval_queue: Some(Arc::clone(&self.dash.approvals)),
            approval_notifier: Some(approval_notifier),
            shared_mcp,
            prompter_override: None,
            desktop_bridge: None,
            skill_filter: None,
        })?;
        self.active_interrupts = Some(Arc::clone(&built.agent.interrupts));
        let arc = Arc::new(tokio::sync::Mutex::new(built.agent));
        self.cached_agent = Some(Arc::clone(&arc));
        Ok(arc)
    }

    async fn handle_command(&mut self, cmd: UiCommand) {
        match cmd {
            UiCommand::RefreshAll => self.refresh_all().await,
            UiCommand::SwitchProfile(prof) => {
                self.active_profile = prof;
                self.active_session_id =
                    format!("desk_{}", &Uuid::new_v4().simple().to_string()[..10]);
                self.stop_and_invalidate_agent(true).await;
                if let Ok((_, db)) = self.dash.open_profile_db(Some(&self.active_profile)) {
                    let _ = db.cleanup_stale_turn_leases();
                }
                self.emit(BackendEvent::SessionSelected {
                    session_id: self.active_session_id.clone(),
                    messages: Vec::new(),
                });
                self.refresh_all().await;
            }
            UiCommand::CreateProfile {
                name,
                model,
                soul_md,
            } => {
                let body = json!({
                    "name": name,
                    "model": if model.trim().is_empty() { Value::Null } else { json!(model.trim()) },
                    "soul_md": soul_md,
                })
                .to_string();
                if let Some(r) = handle_dashboard_http_with_query(
                    &self.dash,
                    "POST",
                    "/api/dashboard/profiles",
                    &BTreeMap::new(),
                    body.as_bytes(),
                )
                .await
                {
                    if r.status < 300 {
                        self.active_profile = name.clone();
                        self.active_session_id =
                            format!("desk_{}", &Uuid::new_v4().simple().to_string()[..10]);
                        self.stop_and_invalidate_agent(true).await;
                        self.emit(BackendEvent::SessionSelected {
                            session_id: self.active_session_id.clone(),
                            messages: Vec::new(),
                        });
                        self.toast(format!("Created profile '{name}'"), false);
                        self.refresh_all().await;
                    } else {
                        self.toast(files_core::extract_api_error_message(&r.body), true);
                    }
                }
            }
            UiCommand::NewSession => {
                self.active_session_id =
                    format!("desk_{}", &Uuid::new_v4().simple().to_string()[..10]);
                self.stop_and_invalidate_agent(false).await;
                self.emit(BackendEvent::SessionSelected {
                    session_id: self.active_session_id.clone(),
                    messages: Vec::new(),
                });
                self.load_sessions().await;
            }
            UiCommand::SelectSession(sid) => {
                self.active_session_id = sid.clone();
                self.stop_and_invalidate_agent(false).await;
                let mut messages = Vec::new();
                if let Ok((_, db)) = self.dash.open_profile_db(Some(&self.active_profile))
                    && let Ok(rows) = db.get_messages(&sid)
                {
                    for m in rows {
                        // Filter out System and raw Tool result JSON messages (DESK-04).
                        if matches!(m.role, Role::System | Role::Tool) {
                            continue;
                        }
                        let content = m
                            .content
                            .as_ref()
                            .map(MessageContent::as_text)
                            .unwrap_or_default();
                        let reasoning = m.reasoning.or(m.reasoning_content).unwrap_or_default();
                        if m.role == Role::Assistant
                            && content.trim().is_empty()
                            && reasoning.trim().is_empty()
                        {
                            continue;
                        }
                        messages.push(LoadedChatMessage {
                            role: m.role.as_str().to_string(),
                            content,
                            reasoning,
                        });
                    }
                }
                self.emit(BackendEvent::SessionSelected {
                    session_id: sid,
                    messages,
                });
            }
            UiCommand::DeleteSession(sid) => {
                let path = format!("/api/dashboard/sessions/{sid}");
                if let Some(r) = handle_dashboard_http_with_query(
                    &self.dash,
                    "DELETE",
                    &path,
                    &self.prof_query(),
                    &[],
                )
                .await
                    && r.status >= 300
                {
                    self.toast(files_core::extract_api_error_message(&r.body), true);
                }
                if self.active_session_id == sid {
                    self.active_session_id =
                        format!("desk_{}", &Uuid::new_v4().simple().to_string()[..10]);
                    self.stop_and_invalidate_agent(false).await;
                    self.emit(BackendEvent::SessionSelected {
                        session_id: self.active_session_id.clone(),
                        messages: Vec::new(),
                    });
                }
                self.load_sessions().await;
            }
            UiCommand::RefreshSessions => self.load_sessions().await,
            UiCommand::SendMessage { text, attachments } => {
                let turn_sid = self.active_session_id.clone();
                let (content, oversized_images) = build_multimodal_content(&text, &attachments);
                if !oversized_images.is_empty() {
                    self.toast(
                        format!(
                            "Image(s) > 8 MB attached as file reference only: {}",
                            oversized_images.join(", ")
                        ),
                        false,
                    );
                }
                let agent_arc = match self.ensure_agent().await {
                    Ok(a) => a,
                    Err(e) => {
                        self.emit(BackendEvent::TurnEvent {
                            session_id: turn_sid.clone(),
                            event: TurnEvent::TurnError(e),
                        });
                        self.emit(BackendEvent::TurnCompleted {
                            session_id: turn_sid,
                        });
                        return;
                    }
                };
                let ev_tx = self.ev_tx.clone();
                let ctx = self.ctx.clone();
                tokio::spawn(async move {
                    let (tx, mut rx) = unbounded_channel::<TurnEvent>();
                    let ev_fwd = ev_tx.clone();
                    let ctx_fwd = ctx.clone();
                    let fwd_sid = turn_sid.clone();
                    let emitted_error = Arc::new(std::sync::atomic::AtomicBool::new(false));
                    let emitted_error_fwd = Arc::clone(&emitted_error);
                    let fwd_task = tokio::spawn(async move {
                        while let Some(ev) = rx.recv().await {
                            if matches!(ev, TurnEvent::TurnError(_)) {
                                emitted_error_fwd.store(true, std::sync::atomic::Ordering::SeqCst);
                            }
                            let _ = ev_fwd.send(BackendEvent::TurnEvent {
                                session_id: fwd_sid.clone(),
                                event: ev,
                            });
                            ctx_fwd.request_repaint();
                        }
                    });
                    {
                        let mut agent = agent_arc.lock().await;
                        agent.set_turn_events(Some(tx.clone()));
                        let res = agent.run_conversation_content(content).await;
                        agent.set_turn_events(None);
                        if let Err(e) = res
                            && !emitted_error.load(std::sync::atomic::Ordering::SeqCst)
                        {
                            let _ = tx.send(TurnEvent::TurnError(
                                hermes_types::redaction::sanitize_error_text(&e.to_string()),
                            ));
                        }
                    }
                    drop(tx);
                    let _ = fwd_task.await;
                    let _ = ev_tx.send(BackendEvent::TurnCompleted {
                        session_id: turn_sid,
                    });
                    ctx.request_repaint();
                });
            }
            UiCommand::StopTurn => {
                if let Some(ref intr) = self.active_interrupts {
                    intr.interrupt(Some("desktop:stop"), false).await;
                    self.toast("Stop signal sent to active turn.", false);
                }
            }
            UiCommand::RefreshKanban => self.load_kanban(),
            UiCommand::KanbanCreate {
                title,
                description,
                status,
                priority,
                labels,
            } => {
                match kanban_core::create_task(
                    &self.profile_dir(),
                    &title,
                    &description,
                    &status,
                    &priority,
                    labels,
                ) {
                    Ok(_) => {
                        self.toast("Kanban task created.", false);
                        self.load_kanban();
                    }
                    Err(e) => self.toast(e, true),
                }
            }
            UiCommand::KanbanUpdate {
                id,
                title,
                description,
                status,
                priority,
                labels,
            } => {
                match kanban_core::update_task(
                    &self.profile_dir(),
                    &id,
                    title.as_deref(),
                    description.as_deref(),
                    status.as_deref(),
                    priority.as_deref(),
                    labels,
                ) {
                    Ok(_) => self.load_kanban(),
                    Err(e) => self.toast(e, true),
                }
            }
            UiCommand::KanbanComment { id, body } => {
                match kanban_core::add_comment(&self.profile_dir(), &id, "desktop", &body) {
                    Ok(_) => {
                        self.toast("Comment added.", false);
                        self.load_kanban();
                    }
                    Err(e) => self.toast(e, true),
                }
            }
            UiCommand::KanbanDelete(id) => {
                match kanban_core::delete_task(&self.profile_dir(), &id) {
                    Ok(_) => {
                        self.toast("Task deleted.", false);
                        self.load_kanban();
                    }
                    Err(e) => self.toast(e, true),
                }
            }
            UiCommand::ListFiles(rel) => self.load_files(&rel),
            UiCommand::ReadFile(rel) => {
                let root = self.effective_workspace_dir();
                match files_core::read_workspace_file(&root, &rel) {
                    Ok(f) => self.emit(BackendEvent::FileRead(f)),
                    Err(e) => self.toast(e, true),
                }
            }
            UiCommand::WriteFile { rel_path, content } => {
                let root = self.effective_workspace_dir();
                match files_core::write_workspace_file(&root, &rel_path, &content) {
                    Ok(norm) => {
                        self.toast(format!("Saved {norm}"), false);
                        if let Ok(f) = files_core::read_workspace_file(&root, &norm) {
                            self.emit(BackendEvent::FileRead(f));
                        }
                        let parent = Path::new(&norm)
                            .parent()
                            .map(|p| p.to_string_lossy().replace('\\', "/"))
                            .unwrap_or_default();
                        self.load_files(&parent);
                    }
                    Err(e) => self.toast(e, true),
                }
            }
            UiCommand::LoadMemory => self.load_memory().await,
            UiCommand::SaveMemory { target, content } => {
                let body = json!({
                    "profile": self.active_profile,
                    "target": target,
                    "content": content,
                })
                .to_string();
                if let Some(r) = handle_dashboard_http_with_query(
                    &self.dash,
                    "PUT",
                    "/api/dashboard/memory",
                    &self.prof_query(),
                    body.as_bytes(),
                )
                .await
                {
                    if r.status == 200 {
                        self.stop_and_invalidate_agent(false).await;
                        self.toast(
                            format!("Saved {}.md (sessions refreshed)", target.to_uppercase()),
                            false,
                        );
                        self.load_memory().await;
                    } else {
                        self.toast(files_core::extract_api_error_message(&r.body), true);
                    }
                }
            }
            UiCommand::LoadSkills => self.load_skills().await,
            UiCommand::SaveSkill { name, content } => {
                let body = json!({
                    "profile": self.active_profile,
                    "name": name,
                    "content": content,
                })
                .to_string();
                if let Some(r) = handle_dashboard_http_with_query(
                    &self.dash,
                    "PUT",
                    "/api/dashboard/skills",
                    &self.prof_query(),
                    body.as_bytes(),
                )
                .await
                {
                    if r.status == 200 {
                        self.stop_and_invalidate_agent(false).await;
                        self.toast(format!("Saved skill '{name}'"), false);
                        self.load_skills().await;
                    } else {
                        self.toast(files_core::extract_api_error_message(&r.body), true);
                    }
                }
            }
            UiCommand::LoadBudgetAndRouter => self.load_budget_and_router().await,
            UiCommand::SaveRouter {
                enabled,
                fast,
                balanced,
                frontier,
            } => {
                let body = json!({
                    "profile": self.active_profile,
                    "enabled": enabled,
                    "fast_model": fast,
                    "balanced_model": balanced,
                    "frontier_model": frontier,
                })
                .to_string();
                if let Some(r) = handle_dashboard_http_with_query(
                    &self.dash,
                    "PUT",
                    "/api/dashboard/router",
                    &self.prof_query(),
                    body.as_bytes(),
                )
                .await
                {
                    if r.status == 200 {
                        self.stop_and_invalidate_agent(false).await;
                        self.toast("Saved Smart Model Router config.", false);
                        self.emit_profiles_and_status();
                        self.load_budget_and_router().await;
                    } else {
                        self.toast(files_core::extract_api_error_message(&r.body), true);
                    }
                }
            }
            UiCommand::LoadCronAndApprovals => self.load_cron_and_approvals().await,
            UiCommand::CreateCron {
                name,
                schedule,
                prompt,
            } => {
                let body = json!({
                    "profile": self.active_profile,
                    "name": name,
                    "schedule": schedule,
                    "prompt": prompt,
                })
                .to_string();
                if let Some(r) = handle_dashboard_http_with_query(
                    &self.dash,
                    "POST",
                    "/api/dashboard/cron",
                    &self.prof_query(),
                    body.as_bytes(),
                )
                .await
                {
                    if r.status < 300 {
                        self.toast("Cron job created.", false);
                        self.load_cron_and_approvals().await;
                    } else {
                        self.toast(files_core::extract_api_error_message(&r.body), true);
                    }
                }
            }
            UiCommand::DeleteCron(id) => {
                let mut q = self.prof_query();
                q.insert("id".to_string(), id);
                if let Some(r) = handle_dashboard_http_with_query(
                    &self.dash,
                    "DELETE",
                    "/api/dashboard/cron",
                    &q,
                    &[],
                )
                .await
                {
                    if r.status < 300 {
                        self.toast("Cron job deleted.", false);
                    } else {
                        self.toast(files_core::extract_api_error_message(&r.body), true);
                    }
                }
                self.load_cron_and_approvals().await;
            }
            UiCommand::ResolveApproval {
                request_id,
                decision,
            } => match self.dash.approvals.resolve(&request_id, &decision) {
                Ok(_) => {
                    self.toast(format!("Approval {request_id} -> {decision}"), false);
                    self.load_cron_and_approvals().await;
                }
                Err(e) => self.toast(e, true),
            },
            UiCommand::LoadMcp => self.load_mcp().await,
            UiCommand::SaveMcp {
                name,
                transport,
                command,
                args,
                url,
                bearer_token,
                enabled,
                deferred,
            } => {
                let body = json!({
                    "profile": self.active_profile,
                    "name": name,
                    "transport": transport,
                    "command": command,
                    "args": args,
                    "url": url,
                    "bearer_token": if bearer_token.trim().is_empty() { Value::Null } else { json!(bearer_token) },
                    "enabled": enabled,
                    "deferred": deferred,
                })
                .to_string();
                if let Some(r) = handle_dashboard_http_with_query(
                    &self.dash,
                    "PUT",
                    "/api/dashboard/mcp",
                    &self.prof_query(),
                    body.as_bytes(),
                )
                .await
                {
                    if r.status == 200 {
                        self.stop_and_invalidate_agent(true).await;
                        self.toast(format!("Saved MCP server '{name}'"), false);
                        self.emit_profiles_and_status();
                        self.load_mcp().await;
                    } else {
                        self.toast(files_core::extract_api_error_message(&r.body), true);
                    }
                }
            }
            UiCommand::DeleteMcp(name) => {
                let mut q = self.prof_query();
                q.insert("name".to_string(), name.clone());
                if let Some(r) = handle_dashboard_http_with_query(
                    &self.dash,
                    "DELETE",
                    "/api/dashboard/mcp",
                    &q,
                    &[],
                )
                .await
                {
                    if r.status < 300 {
                        self.stop_and_invalidate_agent(true).await;
                        self.toast(format!("Deleted MCP server '{name}'"), false);
                        self.emit_profiles_and_status();
                    } else {
                        self.toast(files_core::extract_api_error_message(&r.body), true);
                    }
                }
                self.load_mcp().await;
            }
            UiCommand::TestMcp(name) => {
                let body = json!({ "profile": self.active_profile, "name": name }).to_string();
                if let Some(r) = handle_dashboard_http_with_query(
                    &self.dash,
                    "POST",
                    "/api/dashboard/mcp/test",
                    &self.prof_query(),
                    body.as_bytes(),
                )
                .await
                    && let Ok(v) = serde_json::from_slice::<Value>(&r.body)
                {
                    let ok = v["ok"].as_bool().unwrap_or(false);
                    let tools = v["tools"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    let error = v["error"].as_str().map(str::to_string);
                    self.emit(BackendEvent::McpTestResult {
                        name,
                        ok,
                        tools,
                        error,
                    });
                }
            }
            UiCommand::LoadSettings => self.load_settings().await,
            UiCommand::SaveSettings {
                model_default,
                model_provider,
                max_spawn_depth,
                max_concurrent_children,
                semantic_enabled,
                os_sandbox_enabled,
                budget_enabled,
                daily_limit,
                monthly_limit,
                session_limit,
            } => {
                let body = json!({
                    "profile": self.active_profile,
                    "settings": {
                        "model_default": model_default,
                        "model_provider": model_provider,
                        "delegation_max_spawn_depth": max_spawn_depth,
                        "delegation_max_concurrent_children": max_concurrent_children,
                        "semantic_enabled": semantic_enabled,
                        "os_sandbox_enabled": os_sandbox_enabled,
                        "budget": {
                            "enabled": budget_enabled,
                            "daily_limit_usd": daily_limit,
                            "monthly_limit_usd": monthly_limit,
                            "per_session_limit_usd": session_limit,
                        }
                    }
                })
                .to_string();
                if let Some(r) = handle_dashboard_http_with_query(
                    &self.dash,
                    "PUT",
                    "/api/dashboard/settings",
                    &self.prof_query(),
                    body.as_bytes(),
                )
                .await
                {
                    if r.status == 200 {
                        self.stop_and_invalidate_agent(false).await;
                        self.toast("Settings saved (sessions refreshed).", false);
                        self.emit_profiles_and_status();
                        self.load_settings().await;
                    } else {
                        self.toast(files_core::extract_api_error_message(&r.body), true);
                    }
                }
            }
            UiCommand::SaveEnvKey { key, value, delete } => {
                let body = json!({
                    "profile": self.active_profile,
                    "env_updates": [{ "key": key, "value": value, "delete": delete }]
                })
                .to_string();
                if let Some(r) = handle_dashboard_http_with_query(
                    &self.dash,
                    "PUT",
                    "/api/dashboard/settings",
                    &self.prof_query(),
                    body.as_bytes(),
                )
                .await
                {
                    if r.status == 200 {
                        self.stop_and_invalidate_agent(false).await;
                        self.toast(
                            if delete {
                                format!("Removed .env key '{key}'")
                            } else {
                                format!("Updated .env key '{key}'")
                            },
                            false,
                        );
                        self.load_settings().await;
                    } else {
                        self.toast(files_core::extract_api_error_message(&r.body), true);
                    }
                }
            }
            UiCommand::ExportBackup(dest_path) => {
                if let Some(r) = handle_dashboard_http_with_query(
                    &self.dash,
                    "GET",
                    "/api/dashboard/backup",
                    &self.prof_query(),
                    &[],
                )
                .await
                {
                    if r.status == 200 {
                        match std::fs::write(&dest_path, &r.body) {
                            Ok(()) => self
                                .toast(format!("Backup saved to {}", dest_path.display()), false),
                            Err(e) => self.toast(format!("Backup write failed: {e}"), true),
                        }
                    } else {
                        self.toast(
                            format!(
                                "Backup failed: {}",
                                files_core::extract_api_error_message(&r.body)
                            ),
                            true,
                        );
                    }
                }
            }
        }
    }
}

fn build_dashboard_state(root: &Path, workspace_override: Option<PathBuf>) -> Arc<DashboardState> {
    let paths = HermesPaths::from_home(root);
    let cfg = HermesConfig::load(&paths).unwrap_or_default();
    let db = Arc::new(
        SessionDb::open(paths.state_db_path(), &cfg.database)
            .or_else(|_| SessionDb::open_in_memory())
            .unwrap_or_else(|_| {
                // Fallback impossible for in-memory SQLite unless OOM
                std::process::abort()
            }),
    );
    let _ = db.cleanup_stale_turn_leases();
    let mut mem = MemoryStore::new(
        paths.memories_dir(),
        cfg.memory.memory_char_limit,
        cfg.memory.user_char_limit,
    );
    let _ = mem.load_from_disk();
    let cron: Arc<dyn CronStore> = Arc::new(FileCronStore::new(paths.cron_dir()));
    let ws = workspace_override
        .or_else(|| cfg.terminal.cwd.as_deref().map(PathBuf::from))
        .unwrap_or_else(|| root.to_path_buf());
    Arc::new(
        DashboardState::new(
            db,
            cfg.extensions.budget,
            Arc::new(Mutex::new(mem)),
            paths.skills_dir(),
            Some(cron),
        )
        .with_home_dir(root.to_path_buf())
        .with_workspace_dir(ws)
        .with_soul_path(paths.soul_md_path())
        .with_mcp_tester(Arc::new(LiveMcpConnectionTester)),
    )
}

fn build_multimodal_content(
    text: &str,
    attachments: &[PendingChatAttachment],
) -> (MessageContent, Vec<String>) {
    if attachments.is_empty() {
        return (MessageContent::Text(text.to_string()), Vec::new());
    }
    let mut notes = Vec::new();
    let mut img_parts = Vec::new();
    let mut oversized_images = Vec::new();
    for att in attachments {
        if att.is_image {
            match std::fs::read(&att.path) {
                Ok(bytes) if bytes.len() <= 8 * 1024 * 1024 => {
                    let ext = att
                        .path
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|s| s.to_ascii_lowercase())
                        .unwrap_or_default();
                    let mime = match ext.as_str() {
                        "png" => "image/png",
                        "webp" => "image/webp",
                        _ => "image/jpeg",
                    };
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    img_parts.push(ContentPart::ImageUrl {
                        image_url: ImageUrl {
                            url: format!("data:{mime};base64,{b64}"),
                            detail: Some("auto".to_string()),
                        },
                    });
                    notes.push(format!(
                        "[Attached Image: name={}, local_path={}]",
                        att.name,
                        att.path.display()
                    ));
                }
                Ok(_) => {
                    oversized_images.push(att.name.clone());
                    notes.push(format!(
                        "[Attached Image (>8MB, path reference only): name={}, local_path={}]",
                        att.name,
                        att.path.display()
                    ));
                }
                Err(_) => {
                    notes.push(format!(
                        "[Attached File: name={}, local_path={}]",
                        att.name,
                        att.path.display()
                    ));
                }
            }
        } else {
            notes.push(format!(
                "[Attached File: name={}, local_path={}]",
                att.name,
                att.path.display()
            ));
        }
    }
    let combined = if text.trim().is_empty() {
        notes.join("\n")
    } else {
        format!("{}\n\n{}", text.trim(), notes.join("\n"))
    };
    let content = if img_parts.is_empty() {
        MessageContent::Text(combined)
    } else {
        let mut parts = Vec::with_capacity(img_parts.len() + 1);
        parts.push(ContentPart::Text { text: combined });
        parts.extend(img_parts);
        MessageContent::Parts(parts)
    };
    (content, oversized_images)
}
