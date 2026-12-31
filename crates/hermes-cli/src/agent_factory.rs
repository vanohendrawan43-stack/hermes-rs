//! Unified Production `AIAgent` Builder (`agent_factory.rs`, Wave 2A).
//!
//! Used by ALL live entrypoints (`chat`, `gateway`, `api_server`, `cron`, `acp`, `tui_gateway`)
//! so every surface gets the full production stack:
//! - All 60 built-in tools (`register_all_builtin_tools`)
//! - `McpManager` (when `connect_mcp` is enabled)
//! - WASM plugin sandbox (`register_wasm_plugins_from_dir`)
//! - `FileCronStore`, `HermesApprovalGate` (bridged to `DashboardApprovalQueue`)
//! - `LocalSubagentRunner`, `MemoryStore`, 3-tier `Skills`, `SessionDb`
//! - `BudgetGuard`, `ModelRouter`, `AuxiliaryClient`
//! - `SemanticMemoryIndex` (auto-indexing + `OpenAiCompatEmbeddingProvider` / `LocalHashEmbeddingProvider`)
//! - `with_replay_recording(true)` and live `TelemetrySink`

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use hermes_core::agent::{AIAgent, AgentConfig, TurnOutcome};
use hermes_core::hooks::{HookRunner, ShellHook};
use hermes_core::subagents::LocalSubagentRunner;
use hermes_dashboard::approvals::DashboardApprovalQueue;
use hermes_gateway::cron::store::FileCronStore;
use hermes_memory::budget::BudgetGuard;
use hermes_memory::curator::{CuratorConfig, CuratorReport, SkillCurator};
use hermes_memory::files::MemoryStore;
use hermes_memory::fs_utils::atomic_write_text;
use hermes_memory::semantic::{
    EmbeddingProvider, LocalHashEmbeddingProvider, OpenAiCompatEmbeddingProvider,
    SemanticMemoryIndex,
};
use hermes_memory::skills::{SkillSearchRoot, SkillTier, discover_skills};
use hermes_memory::sqlite::SessionDb;
use hermes_providers::ProviderTransport;
use hermes_providers::auxiliary::AuxiliaryClient;
use hermes_providers::router::{ModelRouter, RouterTier};
use hermes_sandbox::TerminalBackend;
use hermes_sandbox::daytona::{DaytonaBackend, DaytonaConfig};
use hermes_sandbox::docker::{DockerBackend, DockerSandboxConfig};
use hermes_sandbox::local::LocalBackend;
use hermes_sandbox::modal::{ModalAuth, ModalBackend, ModalConfig};
use hermes_sandbox::ssh::{SshBackend, SshConfig};
use hermes_sandbox::vercel::{VercelSandboxBackend, VercelSandboxConfig};
use hermes_tools::approval::{ApprovalMode, HermesApprovalGate, InteractivePrompter};
use hermes_tools::builtin::connectors::ConnectorsStore;
use hermes_tools::builtin::desktop::DesktopUiBridge;
use hermes_tools::builtin::todo::TodoStore;
use hermes_tools::builtin::{
    CoreToolDeps, ExtendedToolDeps, register_all_builtin_tools, register_semantic_search_tool,
    register_wasm_plugins_from_dir,
};
use hermes_tools::mcp::McpManager;
use hermes_tools::registry::ToolRegistry;
use hermes_types::config::HermesConfig;
use hermes_types::paths::HermesPaths;
use hermes_types::redaction::log_stderr;
use hermes_types::traits::{
    ApprovalDecision, AuxiliaryLlm, BudgetChecker, CronStore, TelemetrySink, ToolDispatcher,
};
use hermes_types::wire::ReasoningEffort;
use parking_lot::Mutex;
use uuid::Uuid;

use crate::acp::AgentFactory;
use crate::{build_transport, lookup_env_key, merged_env_map};

/// Optional callback invoked when `DashboardApprovalPrompter` enqueues a pending approval
/// so the originating chat platform (e.g. Telegram) can immediately notify the user (Wave 3 Bug #7).
pub type ApprovalNotifyCallback = Arc<dyn Fn(String, String, String) + Send + Sync>;

/// Interactive approval prompter that forwards `Manual`/`Ask` requests into `DashboardApprovalQueue`
/// and blocks until an operator clicks Approve or Deny in the Web Dashboard.
pub struct DashboardApprovalPrompter {
    queue: Arc<DashboardApprovalQueue>,
    session_id: String,
    timeout: Duration,
    notifier: Option<ApprovalNotifyCallback>,
}

impl DashboardApprovalPrompter {
    pub fn new(
        queue: Arc<DashboardApprovalQueue>,
        session_id: impl Into<String>,
        timeout: Duration,
    ) -> Self {
        Self {
            queue,
            session_id: session_id.into(),
            timeout,
            notifier: None,
        }
    }

    pub fn with_notifier(mut self, notifier: ApprovalNotifyCallback) -> Self {
        self.notifier = Some(notifier);
        self
    }
}

#[async_trait]
impl InteractivePrompter for DashboardApprovalPrompter {
    async fn prompt(&self, title: &str, detail: &str) -> ApprovalDecision {
        if let Some(ref notify) = self.notifier {
            notify(
                self.session_id.clone(),
                title.to_string(),
                detail.to_string(),
            );
        }
        match self
            .queue
            .enqueue_and_wait(&self.session_id, title, detail, self.timeout)
            .await
        {
            Ok(true) => ApprovalDecision::Allow,
            Ok(false) => ApprovalDecision::Deny {
                reason: "denied or timed out in dashboard approval queue".to_string(),
            },
            Err(e) => ApprovalDecision::Deny {
                reason: format!("dashboard approval error: {e}"),
            },
        }
    }
}

/// Live MCP connection tester wired into `DashboardState` (`POST /api/dashboard/mcp/test`, Wave 8).
pub struct LiveMcpConnectionTester;

#[async_trait]
impl hermes_dashboard::pro::McpConnectionTester for LiveMcpConnectionTester {
    async fn test_server(
        &self,
        name: &str,
        cfg: &hermes_types::config::McpServerConfig,
    ) -> Result<Vec<String>, String> {
        let mgr = McpManager::new();
        mgr.add_server(name.to_string(), cfg.clone());
        let res = mgr.connect_server(name).await;
        let out = match res {
            Ok(handle) => Ok(handle.tools().into_iter().map(|t| t.name).collect()),
            Err(e) => Err(e.to_string()),
        };
        mgr.shutdown_all().await;
        out
    }
}

/// Connect all enabled `cfg.mcp_servers` into a shared `Arc<McpManager>` for long-running
/// daemons (`hermes gateway run`, `dashboard`, `desktop`, `acp`, Wave 3 Bug #3).
pub async fn connect_shared_mcp(cfg: &HermesConfig) -> Arc<McpManager> {
    let mgr = Arc::new(McpManager::new());
    for (srv_name, srv_cfg) in &cfg.mcp_servers {
        if !srv_cfg.enabled {
            continue;
        }
        mgr.add_server(srv_name.clone(), srv_cfg.clone());
        match mgr.connect_server(srv_name).await {
            Ok(_) => {
                log_stderr(
                    "INFO",
                    "mcp",
                    &format!("connected shared MCP server '{srv_name}'"),
                );
            }
            Err(e) => {
                log_stderr(
                    "WARN",
                    "mcp",
                    &format!("failed to connect shared MCP server '{srv_name}': {e}"),
                );
            }
        }
    }
    mgr
}

/// Options for assembling a full production `AIAgent`.
#[derive(Clone)]
pub struct ProductionAgentOptions {
    pub paths: HermesPaths,
    pub cfg: HermesConfig,
    pub dotenv: BTreeMap<String, String>,
    pub platform: String,
    pub session_id: Option<String>,
    pub model_override: Option<String>,
    pub provider_override: Option<String>,
    pub base_url_override: Option<String>,
    pub reasoning_override: Option<ReasoningEffort>,
    pub enabled_toolsets: Vec<String>,
    pub yolo: bool,
    pub telemetry: Option<Arc<dyn TelemetrySink>>,
    pub approval_queue: Option<Arc<DashboardApprovalQueue>>,
    pub approval_notifier: Option<ApprovalNotifyCallback>,
    pub shared_mcp: Option<Arc<McpManager>>,
    pub prompter_override: Option<Arc<dyn InteractivePrompter>>,
    pub desktop_bridge: Option<Arc<dyn DesktopUiBridge>>,
    pub skill_filter: Option<Vec<String>>,
}

/// Result of assembling a production `AIAgent` (includes handles for REPL/TUI/MCP shutdown).
pub struct BuiltProductionAgent {
    pub agent: AIAgent,
    pub registry: Arc<ToolRegistry>,
    pub approval_gate: Arc<HermesApprovalGate>,
    pub db: Arc<SessionDb>,
    pub backend: Arc<dyn TerminalBackend>,
    pub mcp_manager: McpManager,
    pub registered_tools_count: usize,
}

/// Select the `TerminalBackend` configured by `cfg.terminal.backend` (`local`, `docker`, `ssh`,
/// `modal`, `daytona`, `vercel`), honoring `cfg.extensions.os` sandbox limits for `local`.
pub fn build_terminal_backend(
    cfg: &HermesConfig,
    cwd: &Path,
    dotenv: &BTreeMap<String, String>,
) -> Arc<dyn TerminalBackend> {
    let os_limits = hermes_os::SandboxLimits {
        kill_on_close: cfg.extensions.os.kill_on_close,
        max_memory_mb: cfg.extensions.os.max_memory_mb,
        max_active_processes: cfg.extensions.os.max_active_processes,
    };
    let make_local = || -> Arc<dyn TerminalBackend> {
        let local = LocalBackend::new(cwd).with_os_limits(
            cfg.extensions.os.enabled || cfg.extensions.os.kill_on_close,
            os_limits.clone(),
        );
        Arc::new(local)
    };

    match cfg.terminal.backend.trim().to_ascii_lowercase().as_str() {
        "docker" => {
            let dcfg = DockerSandboxConfig {
                image: cfg
                    .terminal
                    .docker_image
                    .clone()
                    .unwrap_or_else(|| "ubuntu:24.04".to_string()),
                cwd: cfg
                    .terminal
                    .cwd
                    .clone()
                    .unwrap_or_else(|| "/workspace".to_string()),
                ..Default::default()
            };
            match DockerBackend::new(dcfg) {
                Ok(b) => Arc::new(b),
                Err(e) => {
                    log_stderr(
                        "WARN",
                        "sandbox",
                        &format!("docker backend unavailable ({e}); falling back to local"),
                    );
                    make_local()
                }
            }
        }
        "ssh" => {
            let host = lookup_env_key("TERMINAL_SSH_HOST", dotenv)
                .unwrap_or_else(|| "127.0.0.1".to_string());
            let user =
                lookup_env_key("TERMINAL_SSH_USER", dotenv).unwrap_or_else(|| "root".to_string());
            let mut scfg = SshConfig::new(host, user);
            if let Some(p) =
                lookup_env_key("TERMINAL_SSH_PORT", dotenv).and_then(|s| s.parse::<u16>().ok())
            {
                scfg.port = p;
            }
            scfg.key_path = lookup_env_key("TERMINAL_SSH_KEY", dotenv).map(PathBuf::from);
            scfg.password = lookup_env_key("TERMINAL_SSH_PASSWORD", dotenv);
            Arc::new(SshBackend::new(scfg))
        }
        "modal" => {
            let mode = lookup_env_key("TERMINAL_MODAL_MODE", dotenv)
                .unwrap_or_else(|| "direct".to_string());
            let auth = if mode.eq_ignore_ascii_case("managed") {
                ModalAuth::ManagedGateway {
                    gateway_origin: lookup_env_key("NOUS_GATEWAY_URL", dotenv)
                        .unwrap_or_else(|| "https://portal.nousresearch.com".to_string()),
                    nous_user_token: lookup_env_key("NOUS_API_KEY", dotenv).unwrap_or_default(),
                }
            } else {
                ModalAuth::Direct {
                    endpoint: lookup_env_key("MODAL_API_URL", dotenv)
                        .unwrap_or_else(|| "https://api.modal.com".to_string()),
                    token_id: lookup_env_key("MODAL_TOKEN_ID", dotenv).unwrap_or_default(),
                    token_secret: lookup_env_key("MODAL_TOKEN_SECRET", dotenv).unwrap_or_default(),
                }
            };
            let mcfg = ModalConfig {
                auth,
                image: cfg
                    .terminal
                    .modal_image
                    .clone()
                    .unwrap_or_else(|| "python:3.12-slim".to_string()),
                cwd: cfg
                    .terminal
                    .cwd
                    .clone()
                    .unwrap_or_else(|| "/workspace".to_string()),
                task_id: "hermes".to_string(),
                persistent_filesystem: false,
            };
            match ModalBackend::new(mcfg) {
                Ok(b) => Arc::new(b),
                Err(e) => {
                    log_stderr(
                        "WARN",
                        "sandbox",
                        &format!("modal backend init failed ({e}); falling back to local"),
                    );
                    make_local()
                }
            }
        }
        "daytona" => {
            let api_key = lookup_env_key("DAYTONA_API_KEY", dotenv).unwrap_or_default();
            let dcfg = DaytonaConfig::new(api_key, "ubuntu:24.04", "hermes");
            match DaytonaBackend::new(dcfg) {
                Ok(b) => Arc::new(b),
                Err(e) => {
                    log_stderr(
                        "WARN",
                        "sandbox",
                        &format!("daytona backend init failed ({e}); falling back to local"),
                    );
                    make_local()
                }
            }
        }
        "vercel" | "vercel_sandbox" => {
            let token = lookup_env_key("VERCEL_TOKEN", dotenv).unwrap_or_default();
            let project_id = lookup_env_key("VERCEL_PROJECT_ID", dotenv).unwrap_or_default();
            let vcfg = VercelSandboxConfig::new(token, project_id);
            match VercelSandboxBackend::new(vcfg) {
                Ok(b) => Arc::new(b),
                Err(e) => {
                    log_stderr(
                        "WARN",
                        "sandbox",
                        &format!("vercel backend init failed ({e}); falling back to local"),
                    );
                    make_local()
                }
            }
        }
        _ => make_local(),
    }
}

/// Load shell hooks from `$HERMES_HOME/hooks.json` (if present) into a `HookRunner`.
pub fn load_hook_runner(paths: &HermesPaths) -> HookRunner {
    let mut runner = HookRunner::new();
    let hooks_path = paths.home().join("hooks.json");
    if let Ok(raw) = std::fs::read_to_string(&hooks_path)
        && let Ok(hooks) = serde_json::from_str::<Vec<ShellHook>>(&raw)
    {
        for h in hooks {
            runner.register(h);
        }
    }
    runner
}

/// Hydrate `agent.session_id` and `agent.messages` from `SessionDb` when `--resume <id|latest>`
/// or `--continue` is supplied. Returns the resumed session ID if one was found and loaded.
pub fn hydrate_session_messages(
    agent: &mut AIAgent,
    db: &SessionDb,
    resume: Option<&str>,
    continue_session: Option<&str>,
) -> Option<String> {
    let target = resume.or(continue_session)?;
    let target_id = if target.is_empty() || target.eq_ignore_ascii_case("latest") {
        let sessions = db.list_sessions(20, false).ok()?;
        sessions
            .into_iter()
            .find(|s| s.id != agent.session_id && s.message_count > 0)
            .or_else(|| {
                db.list_sessions(2, false)
                    .ok()?
                    .into_iter()
                    .find(|s| s.id != agent.session_id)
            })
            .map(|s| s.id)?
    } else {
        target.to_string()
    };

    if let Ok(msgs) = db.get_messages(&target_id) {
        agent.session_id = target_id.clone();
        agent.messages = msgs;
        log_stderr(
            "INFO",
            "session",
            &format!(
                "resumed session={} messages={}",
                agent.session_id,
                agent.messages.len()
            ),
        );
        return Some(target_id);
    }
    None
}

/// Consume `TurnOutcome::{should_review_skill, should_review_memory}` after a live turn,
/// invoking `SkillCurator::run_pass` and emitting structured logs/telemetry.
pub fn maybe_run_post_turn_curator(
    outcome: &TurnOutcome,
    paths: &HermesPaths,
    telemetry: Option<&Arc<dyn TelemetrySink>>,
) -> Option<CuratorReport> {
    if !outcome.should_review_skill && !outcome.should_review_memory {
        return None;
    }
    if outcome.should_review_memory {
        log_stderr(
            "INFO",
            "curator",
            "memory review nudge triggered after turn",
        );
    }
    if outcome.should_review_skill {
        let curator = SkillCurator::new(paths.skills_dir(), CuratorConfig::default());
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        match curator.run_pass(now) {
            Ok(report) => {
                log_stderr(
                    "INFO",
                    "curator",
                    &format!(
                        "skill curator pass complete stale={} archived={}",
                        report.marked_stale.len(),
                        report.archived.len()
                    ),
                );
                if let Some(sink) = telemetry {
                    sink.emit(hermes_types::traits::RuntimeTelemetryEvent {
                        kind: "curator.pass".to_string(),
                        session_id: None,
                        detail: format!(
                            "stale={} archived={}",
                            report.marked_stale.len(),
                            report.archived.len()
                        ),
                        latency_ms: None,
                        cost_usd: None,
                    });
                }
                return Some(report);
            }
            Err(e) => {
                log_stderr(
                    "WARN",
                    "curator",
                    &format!("skill curator pass failed: {e}"),
                );
            }
        }
    }
    None
}

/// Load or generate a per-installation 32-byte hex vault passphrase at `$HERMES_HOME/.vault_key`.
pub fn resolve_vault_passphrase(paths: &HermesPaths, dotenv: &BTreeMap<String, String>) -> String {
    if let Some(env_val) = lookup_env_key("HERMES_VAULT_PASSPHRASE", dotenv) {
        return env_val;
    }
    let key_path = paths.home().join(".vault_key");
    if let Ok(existing) = std::fs::read_to_string(&key_path) {
        let trimmed = existing.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let generated = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    if let Err(e) = atomic_write_text(&key_path, &generated, ".vault.") {
        log_stderr(
            "WARN",
            "security",
            &format!("failed to persist {}: {e}", key_path.display()),
        );
    }
    generated
}

fn build_semantic_index(
    db: Arc<SessionDb>,
    cfg: &HermesConfig,
    dotenv: &BTreeMap<String, String>,
) -> Option<Arc<SemanticMemoryIndex>> {
    let sem = &cfg.extensions.semantic;
    let provider: Arc<dyn EmbeddingProvider> = if sem.provider.eq_ignore_ascii_case("openai_compat")
    {
        let base = sem
            .base_url
            .clone()
            .or_else(|| lookup_env_key("OPENAI_BASE_URL", dotenv))
            .unwrap_or_else(|| "https://api.openai.com/v1".to_string());
        let api_key = sem
            .api_key_env
            .as_deref()
            .and_then(|k| lookup_env_key(k, dotenv))
            .or_else(|| lookup_env_key("OPENAI_API_KEY", dotenv));
        match OpenAiCompatEmbeddingProvider::new(base, api_key, &sem.model, sem.dimensions) {
            Ok(p) => Arc::new(p),
            Err(e) => {
                log_stderr(
                    "WARN",
                    "semantic",
                    &format!(
                        "failed to init OpenAiCompatEmbeddingProvider, falling back to LocalHash: {e}"
                    ),
                );
                Arc::new(LocalHashEmbeddingProvider::new(sem.dimensions))
            }
        }
    } else {
        Arc::new(LocalHashEmbeddingProvider::new(sem.dimensions))
    };

    match SemanticMemoryIndex::new(db, provider) {
        Ok(idx) => Some(Arc::new(idx.with_rrf(sem.rrf_alpha, sem.rrf_k))),
        Err(e) => {
            log_stderr(
                "WARN",
                "semantic",
                &format!("failed to init SemanticMemoryIndex: {e}"),
            );
            None
        }
    }
}

fn maybe_wrap_model_router(
    base_transport: Arc<dyn ProviderTransport>,
    cfg: &HermesConfig,
    dotenv: &BTreeMap<String, String>,
    budget: Option<Arc<dyn BudgetChecker>>,
    telemetry: Option<Arc<dyn TelemetrySink>>,
) -> Arc<dyn ProviderTransport> {
    if !cfg.extensions.router.enabled {
        return base_transport;
    }
    let has_openai_base_url = lookup_env_key("OPENAI_BASE_URL", dotenv).is_some();
    let mut router = ModelRouter::new(cfg.extensions.router.clone(), "default");
    if let Some(b) = budget {
        router = router.with_budget(b);
    }
    if let Some(t) = telemetry {
        router = router.with_telemetry(t);
    }
    let mut configured_count = 0usize;
    for (tier, tier_cfg_opt) in [
        (RouterTier::Fast, cfg.extensions.router.fast.as_ref()),
        (
            RouterTier::Balanced,
            cfg.extensions.router.balanced.as_ref(),
        ),
        (
            RouterTier::Frontier,
            cfg.extensions.router.frontier.as_ref(),
        ),
    ] {
        if let Some(tc) = tier_cfg_opt
            && !tc.model.trim().is_empty()
        {
            // When `OPENAI_BASE_URL` (e.g. 9Router / LiteLLM / Ollama) is active, reuse the
            // single shared base_transport across all tiers unless a distinct provider succeeds.
            let t = if let Some(ref prov) = tc.provider
                && !has_openai_base_url
            {
                build_transport(cfg, Some(prov.as_str()), None, dotenv)
                    .unwrap_or_else(|_| Arc::clone(&base_transport))
            } else {
                Arc::clone(&base_transport)
            };
            router = router.with_tier(tier, tc.model.trim().to_string(), t);
            configured_count += 1;
        }
    }
    if configured_count == 0 {
        router = router.with_tier(
            RouterTier::Balanced,
            cfg.model.default.clone(),
            Arc::clone(&base_transport),
        );
    }
    Arc::new(router)
}

/// Synchronously assemble a full production `AIAgent` (usable inside sync `AgentFactory` closures).
pub fn build_production_agent_sync(
    opts: ProductionAgentOptions,
) -> Result<BuiltProductionAgent, String> {
    let cwd = lookup_env_key("HERMES_WORKSPACE_DIR", &opts.dotenv)
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .or_else(|| {
            opts.cfg
                .terminal
                .cwd
                .as_deref()
                .map(PathBuf::from)
                .filter(|p| p.is_dir())
        })
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let model = opts
        .model_override
        .unwrap_or_else(|| opts.cfg.model.default.clone());

    let db = Arc::new(
        SessionDb::open(opts.paths.state_db_path(), &opts.cfg.database)
            .map_err(|e| format!("failed to open state.db: {e}"))?,
    );

    // Always attach BudgetGuard when SessionDb is available so `ext_budget_ledger` records
    // calls & tokens for the Dashboard observatory even when `budget.enabled == false` (Wave 3 Bug #9).
    let budget_guard: Option<Arc<dyn BudgetChecker>> =
        match BudgetGuard::new(Arc::clone(&db), opts.cfg.extensions.budget.clone()) {
            Ok(g) => Some(Arc::new(g)),
            Err(e) => {
                log_stderr(
                    "ERROR",
                    "budget",
                    &format!("failed to initialize BudgetGuard: {e}"),
                );
                None
            }
        };

    let base_transport = build_transport(
        &opts.cfg,
        opts.provider_override.as_deref(),
        opts.base_url_override.as_deref(),
        &opts.dotenv,
    )?;
    let transport = maybe_wrap_model_router(
        Arc::clone(&base_transport),
        &opts.cfg,
        &opts.dotenv,
        budget_guard.clone(),
        opts.telemetry.clone(),
    );
    let auxiliary: Arc<dyn AuxiliaryLlm> = Arc::new(AuxiliaryClient::new(
        Arc::clone(&base_transport),
        model.clone(),
    ));

    let mut mem_store = MemoryStore::new(
        opts.paths.memories_dir(),
        opts.cfg.memory.memory_char_limit,
        opts.cfg.memory.user_char_limit,
    );
    if let Err(e) = mem_store.load_from_disk() {
        log_stderr(
            "WARN",
            "memory",
            &format!("failed to load MEMORY.md/USER.md: {e}"),
        );
    }
    let shared_memory = Arc::new(Mutex::new(mem_store.clone()));

    let skills_create_dir = opts
        .cfg
        .skills
        .create_dir
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| opts.paths.skills_dir());
    let skill_roots = vec![
        SkillSearchRoot {
            tier: SkillTier::Project,
            path: cwd.join(".hermes").join("skills"),
        },
        SkillSearchRoot {
            tier: SkillTier::Local,
            path: opts.paths.skills_dir(),
        },
        SkillSearchRoot {
            tier: SkillTier::CreateDir,
            path: skills_create_dir.clone(),
        },
    ];
    let mut skills_map = match discover_skills(&skill_roots) {
        Ok(m) => m,
        Err(e) => {
            log_stderr("WARN", "skills", &format!("failed to discover skills: {e}"));
            BTreeMap::new()
        }
    };
    if let Some(ref filter) = opts.skill_filter
        && !filter.is_empty()
    {
        skills_map.retain(|name, _| {
            filter
                .iter()
                .any(|want| name.eq_ignore_ascii_case(want.trim()))
        });
    }

    let backend = build_terminal_backend(&opts.cfg, &cwd, &opts.dotenv);
    let mut approvals_cfg = opts.cfg.approvals.clone();
    if opts.yolo {
        approvals_cfg.mode = Some("yolo".to_string());
    }
    let prompter: Option<Arc<dyn InteractivePrompter>> = opts.prompter_override.or_else(|| {
        opts.approval_queue.map(|q| {
            let mut p = DashboardApprovalPrompter::new(
                q,
                opts.session_id.as_deref().unwrap_or("default"),
                Duration::from_secs(120),
            );
            if let Some(notifier) = opts.approval_notifier.clone() {
                p = p.with_notifier(notifier);
            }
            Arc::new(p) as Arc<dyn InteractivePrompter>
        })
    });
    let approval_gate = Arc::new(HermesApprovalGate::from_config(
        &approvals_cfg,
        Some(Arc::clone(&auxiliary)),
        prompter,
    ));
    if opts.yolo {
        approval_gate.set_mode(ApprovalMode::Yolo);
    }

    let enabled_toolsets = if opts.enabled_toolsets.is_empty() {
        vec![format!("hermes-{}", opts.platform)]
    } else {
        opts.enabled_toolsets
    };

    let agent_cfg = AgentConfig {
        model: model.clone(),
        platform: opts.platform.clone(),
        cwd: cwd.clone(),
        enabled_toolsets,
        context_length: opts.cfg.model.context_length.unwrap_or(200_000) as usize,
        max_tokens: Some(8192),
        temperature: None,
        reasoning_effort: opts.reasoning_override,
        streaming: opts.cfg.model.streaming,
        max_iterations: None,
        run_budget_seconds: None,
        is_subagent: false,
        compression: opts.cfg.compression.clone(),
        memory_nudge_interval: opts.cfg.memory.nudge_interval,
        skill_nudge_interval: opts.cfg.skills.creation_nudge_interval,
    };

    let registry = Arc::new(ToolRegistry::new());
    registry.set_approval_gate(approval_gate.clone());
    if let Some(ref sink) = opts.telemetry {
        registry.set_telemetry(Arc::clone(sink));
    }

    let subagent_runner = Arc::new(LocalSubagentRunner::new(
        opts.cfg.delegation.clone(),
        agent_cfg.clone(),
        Arc::clone(&transport),
        Some(Arc::clone(&registry) as Arc<dyn ToolDispatcher>),
        Some(Arc::clone(&auxiliary)),
    ));

    let vault_pass = resolve_vault_passphrase(&opts.paths, &opts.dotenv);
    let mut registered = register_all_builtin_tools(
        &registry,
        CoreToolDeps {
            backend: Arc::clone(&backend),
            memory: Arc::clone(&shared_memory),
            session_db: Arc::clone(&db),
            skill_roots,
            skills_create_dir,
            guard_agent_created_skills: opts.cfg.skills.guard_agent_created,
            approval_gate: Some(approval_gate.clone()),
            subagent_runner: Some(subagent_runner),
            auxiliary_llm: Some(Arc::clone(&auxiliary)),
            clarify_handler: None,
            todo_store: Arc::new(TodoStore::new()),
            web_search_base_url: lookup_env_key("SEARXNG_URL", &opts.dotenv),
        },
        ExtendedToolDeps {
            backend: Arc::clone(&backend),
            auxiliary_llm: Some(Arc::clone(&auxiliary)),
            cron_store: Some(
                Arc::new(FileCronStore::new(opts.paths.cron_dir())) as Arc<dyn CronStore>
            ),
            media_output_dir: opts.paths.home().join("cache").join("media"),
            image_api_base_url: None,
            image_api_key: None,
            video_api_base_url: None,
            video_api_key: None,
            tts_api_base_url: None,
            tts_api_key: None,
            browser_cdp_ws_url: lookup_env_key("HERMES_BROWSER_CDP_URL", &opts.dotenv),
            browser_vault_path: opts.paths.home().join("browser_vault.json"),
            browser_vault_passphrase: vault_pass,
            cua_driver_url: None,
            cua_api_token: None,
            connectors_store: Arc::new(ConnectorsStore::new()),
            discord_api_base_url: None,
            discord_bot_token: lookup_env_key("DISCORD_BOT_TOKEN", &opts.dotenv),
            kanban_db_path: opts.paths.home().join("kanban.json"),
            desktop_bridge: opts.desktop_bridge,
        },
    )
    .map_err(|e| format!("failed to register built-in tools: {e}"))?;

    // Wire `.env`-sourced SEARXNG_URL & TAVILY_API_KEY into `web_search` (Wave 5 Bug #4).
    if let Err(e) = hermes_tools::builtin::register_web_search_with_env(
        &registry,
        lookup_env_key("SEARXNG_URL", &opts.dotenv),
        lookup_env_key("TAVILY_API_KEY", &opts.dotenv),
    ) {
        log_stderr(
            "WARN",
            "web",
            &format!("failed to wire web_search env keys: {e}"),
        );
    }

    // Wire SemanticMemoryIndex into `session_search` and `AIAgent` auto-indexing.
    let semantic_index = build_semantic_index(Arc::clone(&db), &opts.cfg, &opts.dotenv);
    if let Some(ref idx) = semantic_index
        && let Err(e) = register_semantic_search_tool(
            &registry,
            Arc::clone(&db),
            Some(Arc::clone(&auxiliary)),
            Arc::clone(idx),
        )
    {
        log_stderr(
            "WARN",
            "semantic",
            &format!("failed to wire semantic session_search: {e}"),
        );
    }

    // Load WASM plugins from `$HERMES_HOME/plugins/wasm` (or configured dir).
    let wasm_dir = opts
        .cfg
        .extensions
        .wasm
        .plugins_dir
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(|| hermes_wasm::default_wasm_plugins_dir(opts.paths.home()));
    if wasm_dir.is_dir() {
        match register_wasm_plugins_from_dir(&registry, &wasm_dir) {
            Ok(wasm_names) if !wasm_names.is_empty() => {
                log_stderr(
                    "INFO",
                    "wasm",
                    &format!(
                        "loaded {} WASM plugin(s): {}",
                        wasm_names.len(),
                        wasm_names.join(", ")
                    ),
                );
                registered.extend(wasm_names);
            }
            Ok(_) => {}
            Err(e) => log_stderr("WARN", "wasm", &format!("failed to load WASM plugins: {e}")),
        }
    }

    // Register tools from any pre-connected shared MCP manager (gateway/dashboard/acp, Wave 3 Bug #3).
    if let Some(ref shared_mcp) = opts.shared_mcp {
        for (srv_name, srv_cfg) in &opts.cfg.mcp_servers {
            if !srv_cfg.enabled {
                continue;
            }
            match shared_mcp.register_into_registry(srv_name, &registry, None) {
                Ok(names) => registered.extend(names),
                Err(e) => log_stderr(
                    "WARN",
                    "mcp",
                    &format!("failed to register shared MCP server '{srv_name}' tools: {e}"),
                ),
            }
        }
    }

    let mut agent = AIAgent::new(agent_cfg, transport, Some(auxiliary))
        .with_tool_dispatcher(Arc::clone(&registry) as Arc<dyn ToolDispatcher>)
        .with_session_db(Arc::clone(&db))
        .with_memory_store(mem_store)
        .with_skills(skills_map)
        .with_replay_recording(true);
    agent.hooks = load_hook_runner(&opts.paths);

    // Attach optional fallback transport when configured via env or config.yaml `fallback_provider`.
    let fallback_provider =
        lookup_env_key("HERMES_FALLBACK_PROVIDER", &opts.dotenv).or_else(|| {
            opts.cfg
                .extra
                .get("fallback_provider")
                .and_then(|v| v.as_str().map(str::to_string))
        });
    if let Some(fb_prov) = fallback_provider
        && let Ok(fb_transport) = build_transport(&opts.cfg, Some(&fb_prov), None, &opts.dotenv)
    {
        agent = agent.with_fallback_transport(fb_transport);
    }

    if let Some(sid) = opts.session_id {
        agent = agent.with_session_id(sid.clone());
        // Automatically hydrate recent persisted messages on session reopen/restart and repair
        // any orphaned `tool_calls` from an interrupted prior turn (Wave 3 Bug #2).
        if let Ok(existing) = db.get_messages(&sid)
            && !existing.is_empty()
        {
            const MAX_HYDRATE_MESSAGES: usize = 50;
            let start = existing.len().saturating_sub(MAX_HYDRATE_MESSAGES);
            let slice = existing[start..].to_vec();
            let (repaired, _) = hermes_types::session_rules::repair_message_sequence(slice);
            agent.messages = repaired;
        }
    }
    if let Some(guard) = budget_guard {
        agent = agent.with_budget_guard(guard);
    }
    if let Some(sink) = opts.telemetry {
        agent = agent.with_telemetry(sink);
    }
    if opts.cfg.extensions.semantic.enabled
        && let Some(idx) = semantic_index
    {
        agent = agent.with_semantic_index(idx);
    }

    if let Err(e) = db.create_session(
        &agent.session_id,
        &opts.platform,
        Some(&opts.platform),
        None,
        None,
        Some(model.as_str()),
        None,
        None,
    ) {
        log_stderr(
            "WARN",
            "sqlite",
            &format!("create_session({}) warning: {e}", agent.session_id),
        );
    }

    let registered_tools_count = registered.len();
    Ok(BuiltProductionAgent {
        agent,
        registry,
        approval_gate,
        db,
        backend,
        mcp_manager: McpManager::new(),
        registered_tools_count,
    })
}

/// Async production agent builder that also connects enabled `cfg.mcp_servers`.
pub async fn build_production_agent(
    opts: ProductionAgentOptions,
) -> Result<BuiltProductionAgent, String> {
    let mcp_servers = opts.cfg.mcp_servers.clone();
    let built = build_production_agent_sync(opts)?;
    for (srv_name, srv_cfg) in &mcp_servers {
        if !srv_cfg.enabled {
            continue;
        }
        built
            .mcp_manager
            .add_server(srv_name.clone(), srv_cfg.clone());
        match built.mcp_manager.connect_server(srv_name).await {
            Ok(_) => {
                if let Err(e) =
                    built
                        .mcp_manager
                        .register_into_registry(srv_name, &built.registry, None)
                {
                    log_stderr(
                        "WARN",
                        "mcp",
                        &format!("failed to register tools from MCP server '{srv_name}': {e}"),
                    );
                }
            }
            Err(e) => {
                log_stderr(
                    "WARN",
                    "mcp",
                    &format!("failed to connect MCP server '{srv_name}': {e}"),
                );
            }
        }
    }
    Ok(built)
}

/// Build a reusable `AgentFactory` backed by `build_production_agent_sync` for
/// `gateway`, `api_server`, `cron`, `acp`, and `tui_gateway`.
pub fn production_agent_factory(
    paths: HermesPaths,
    platform: impl Into<String>,
    telemetry: Option<Arc<dyn TelemetrySink>>,
    approval_queue: Option<Arc<DashboardApprovalQueue>>,
) -> AgentFactory {
    production_agent_factory_with_desktop(paths, platform, telemetry, approval_queue, None)
}

/// Build a reusable `AgentFactory` that also injects a `DesktopUiBridge` (for `TuiGatewayServer`).
pub fn production_agent_factory_with_desktop(
    paths: HermesPaths,
    platform: impl Into<String>,
    telemetry: Option<Arc<dyn TelemetrySink>>,
    approval_queue: Option<Arc<DashboardApprovalQueue>>,
    desktop_bridge: Option<Arc<dyn DesktopUiBridge>>,
) -> AgentFactory {
    production_agent_factory_full(
        paths,
        platform,
        telemetry,
        approval_queue,
        None,
        None,
        desktop_bridge,
    )
}

/// Full production `AgentFactory` supporting shared `McpManager`, `ApprovalNotifyCallback`,
/// `DesktopUiBridge`, `TelemetrySink`, and `DashboardApprovalQueue`.
#[allow(clippy::too_many_arguments)]
pub fn production_agent_factory_full(
    paths: HermesPaths,
    platform: impl Into<String>,
    telemetry: Option<Arc<dyn TelemetrySink>>,
    approval_queue: Option<Arc<DashboardApprovalQueue>>,
    approval_notifier: Option<ApprovalNotifyCallback>,
    shared_mcp: Option<Arc<McpManager>>,
    desktop_bridge: Option<Arc<dyn DesktopUiBridge>>,
) -> AgentFactory {
    let platform = platform.into();
    Arc::new(move |session_id: &str, model_override: Option<&str>| {
        let cfg = HermesConfig::load(&paths).map_err(|e| e.to_string())?;
        let dotenv = merged_env_map(&paths);
        let built = build_production_agent_sync(ProductionAgentOptions {
            paths: paths.clone(),
            cfg,
            dotenv,
            platform: platform.clone(),
            session_id: Some(session_id.to_string()),
            model_override: model_override.map(str::to_string),
            provider_override: None,
            base_url_override: None,
            reasoning_override: None,
            enabled_toolsets: vec!["hermes-cli".to_string()],
            yolo: false,
            telemetry: telemetry.clone(),
            approval_queue: approval_queue.clone(),
            approval_notifier: approval_notifier.clone(),
            shared_mcp: shared_mcp.clone(),
            prompter_override: None,
            desktop_bridge: desktop_bridge.clone(),
            skill_filter: None,
        })?;
        Ok(built.agent)
    })
}

/// Build a profile-aware `ProfileAgentFactory` for `ApiServerHandle` / Web Chat so selecting
/// `?profile=<name>` loads that profile's isolated `config.yaml`, `SOUL.md`, `memories/`,
/// `skills/`, and `state.db` while inheriting root `.env` credentials as fallback.
#[allow(clippy::too_many_arguments)]
pub fn production_profile_agent_factory(
    root_paths: HermesPaths,
    platform: impl Into<String>,
    telemetry: Option<Arc<dyn TelemetrySink>>,
    approval_queue: Option<Arc<DashboardApprovalQueue>>,
    approval_notifier: Option<ApprovalNotifyCallback>,
    shared_mcp: Option<Arc<McpManager>>,
    desktop_bridge: Option<Arc<dyn DesktopUiBridge>>,
) -> hermes_gateway::ProfileAgentFactory {
    let platform = platform.into();
    let root = root_paths.root();
    Arc::new(
        move |profile: &str, session_id: &str, model_override: Option<&str>| {
            let trimmed = profile.trim();
            let prof_paths = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
                HermesPaths::from_home(&root)
            } else {
                if !hermes_types::constants::is_valid_profile_id(trimmed) {
                    return Err(format!("invalid profile name '{trimmed}'"));
                }
                HermesPaths::from_home(root.join("profiles").join(trimmed))
            };
            let cfg = HermesConfig::load(&prof_paths).map_err(|e| e.to_string())?;
            // Merge root `.env` first, then overlay profile `.env` so API keys from root work seamlessly.
            let mut dotenv = merged_env_map(&HermesPaths::from_home(&root));
            if prof_paths.home() != root.as_path() {
                for (k, v) in merged_env_map(&prof_paths) {
                    dotenv.insert(k, v);
                }
            }
            let built = build_production_agent_sync(ProductionAgentOptions {
                paths: prof_paths,
                cfg,
                dotenv,
                platform: platform.clone(),
                session_id: Some(session_id.to_string()),
                model_override: model_override.map(str::to_string),
                provider_override: None,
                base_url_override: None,
                reasoning_override: None,
                enabled_toolsets: vec!["hermes-cli".to_string()],
                yolo: false,
                telemetry: telemetry.clone(),
                approval_queue: approval_queue.clone(),
                approval_notifier: approval_notifier.clone(),
                shared_mcp: shared_mcp.clone(),
                prompter_override: None,
                desktop_bridge: desktop_bridge.clone(),
                skill_filter: None,
            })?;
            Ok(built.agent)
        },
    )
}
