//! All 60 built-in Hermes tools:
//! - Fase 6C Core (16): `file` (4), `terminal` (2), `web` (2), `skills` (3), `memory` (1),
//!   `session_search` (1), `todo` (1), `clarify` (1), `delegation` (1)
//! - Fase 6D Extended (44): `cronjob` (1), `code_execution` (1), `vision`/`video` (2),
//!   `image_gen`/`video_gen` (2), `tts` (1), `browser` (4), `computer_use` (1),
//!   `connections`/`catalog` (2), `discord`/`discord_admin` (2), `kanban` (15),
//!   `project`/`onboarding`/`desktop_ui` (13).

pub mod browser;
pub mod clarify;
pub mod code_execution;
pub mod computer_use;
pub mod connectors;
pub mod cronjob;
pub mod delegation;
pub mod desktop;
pub mod discord;
pub mod files;
pub mod kanban;
pub mod media_gen;
pub mod memory;
pub mod session_search;
pub mod skills;
pub mod terminal;
pub mod todo;
pub mod tts;
pub mod vision;
pub mod web;

use std::path::PathBuf;
use std::sync::Arc;

use hermes_memory::files::MemoryStore;
use hermes_memory::skills::{SkillSearchRoot, SkillViewCache};
use hermes_memory::sqlite::SessionDb;
use hermes_sandbox::TerminalBackend;
use hermes_types::Result;
use hermes_types::traits::{ApprovalGate, AuxiliaryLlm, CronStore, SubagentRunner, Tool};
use parking_lot::Mutex;

use crate::builtin::browser::{
    BrowserCdpConfig, BrowserCdpTool, BrowserDialogTool, BrowserExecTool, BrowserVaultStore,
    BrowserVaultTool,
};
use crate::builtin::clarify::{ClarifyHandler, ClarifyTool};
use crate::builtin::code_execution::ExecuteCodeTool;
use crate::builtin::computer_use::ComputerUseTool;
use crate::builtin::connectors::{ConnectorsStore, ManageCatalogTool, ManageConnectionsTool};
use crate::builtin::cronjob::CronjobManageTool;
use crate::builtin::delegation::DelegateTaskTool;
use crate::builtin::desktop::{DesktopUiBridge, LocalDesktopUiBridge, build_all_desktop_tools};
use crate::builtin::discord::{DiscordAdminTool, DiscordTool};
use crate::builtin::files::{PatchTool, ReadFileTool, SearchFilesTool, WriteFileTool};
use crate::builtin::kanban::{KanbanStore, build_all_kanban_tools};
use crate::builtin::media_gen::{ImageGenerateTool, VideoGenerateTool};
use crate::builtin::memory::MemoryTool;
use crate::builtin::session_search::SessionSearchTool;
use crate::builtin::skills::{SkillManageTool, SkillViewTool, SkillsListTool};
use crate::builtin::terminal::{BackgroundProcessIndex, ProcessManageTool, TerminalTool};
use crate::builtin::todo::{TodoListTool, TodoStore};
use crate::builtin::tts::TextToSpeechTool;
use crate::builtin::vision::{VideoAnalyzeTool, VisionAnalyzeTool};
use crate::builtin::web::{WebExtractTool, WebSearchTool};
use crate::registry::ToolRegistry;

/// Dependency bundle injected into `register_core_tools`.
pub struct CoreToolDeps {
    pub backend: Arc<dyn TerminalBackend>,
    pub memory: Arc<Mutex<MemoryStore>>,
    pub session_db: Arc<SessionDb>,
    pub skill_roots: Vec<SkillSearchRoot>,
    pub skills_create_dir: PathBuf,
    pub guard_agent_created_skills: bool,
    pub approval_gate: Option<Arc<dyn ApprovalGate>>,
    pub subagent_runner: Option<Arc<dyn SubagentRunner>>,
    pub auxiliary_llm: Option<Arc<dyn AuxiliaryLlm>>,
    pub clarify_handler: Option<Arc<dyn ClarifyHandler>>,
    pub todo_store: Arc<TodoStore>,
    pub web_search_base_url: Option<String>,
}

/// Dependency bundle injected into `register_extended_tools` / `register_all_builtin_tools`.
pub struct ExtendedToolDeps {
    pub backend: Arc<dyn TerminalBackend>,
    pub auxiliary_llm: Option<Arc<dyn AuxiliaryLlm>>,
    pub cron_store: Option<Arc<dyn CronStore>>,
    pub media_output_dir: PathBuf,
    pub image_api_base_url: Option<String>,
    pub image_api_key: Option<String>,
    pub video_api_base_url: Option<String>,
    pub video_api_key: Option<String>,
    pub tts_api_base_url: Option<String>,
    pub tts_api_key: Option<String>,
    pub browser_cdp_ws_url: Option<String>,
    pub browser_vault_path: PathBuf,
    pub browser_vault_passphrase: String,
    pub cua_driver_url: Option<String>,
    pub cua_api_token: Option<String>,
    pub connectors_store: Arc<ConnectorsStore>,
    pub discord_api_base_url: Option<String>,
    pub discord_bot_token: Option<String>,
    pub kanban_db_path: PathBuf,
    pub desktop_bridge: Option<Arc<dyn DesktopUiBridge>>,
}

/// Register all 16 Fase 6C core built-in tools into `registry`.
pub fn register_core_tools(registry: &ToolRegistry, deps: CoreToolDeps) -> Result<Vec<String>> {
    let bg_index = Arc::new(BackgroundProcessIndex::default());
    let skill_view_cache = Arc::new(SkillViewCache::new());

    let tools: Vec<Arc<dyn Tool>> = vec![
        // file (4)
        Arc::new(ReadFileTool::new(Arc::clone(&deps.backend))),
        Arc::new(WriteFileTool::new(Arc::clone(&deps.backend))),
        Arc::new(PatchTool),
        Arc::new(SearchFilesTool::new(Arc::clone(&deps.backend))),
        // terminal (2)
        Arc::new(TerminalTool::new(
            Arc::clone(&deps.backend),
            deps.approval_gate.clone(),
            Arc::clone(&bg_index),
        )),
        Arc::new(ProcessManageTool::new(
            Arc::clone(&deps.backend),
            Arc::clone(&bg_index),
        )),
        // web (2)
        Arc::new(WebSearchTool::new(deps.web_search_base_url)),
        Arc::new(WebExtractTool),
        // skills (3)
        Arc::new(SkillsListTool::new(deps.skill_roots.clone())),
        Arc::new(SkillViewTool::new(deps.skill_roots, skill_view_cache)),
        Arc::new(SkillManageTool::new(
            deps.skills_create_dir,
            deps.guard_agent_created_skills,
            deps.approval_gate.clone(),
        )),
        // memory (1)
        Arc::new(MemoryTool::new(deps.memory, deps.approval_gate.clone())),
        // session_search (1)
        Arc::new(SessionSearchTool::new(deps.session_db, deps.auxiliary_llm)),
        // todo (1)
        Arc::new(TodoListTool::new(deps.todo_store)),
        // clarify (1)
        Arc::new(ClarifyTool::new(deps.clarify_handler)),
        // delegation (1)
        Arc::new(DelegateTaskTool::new(deps.subagent_runner)),
    ];

    let mut names = Vec::with_capacity(tools.len());
    for tool in tools {
        let name = tool.name().to_string();
        registry.register(tool, false, true)?;
        names.push(name);
    }
    Ok(names)
}

/// Register all 44 Fase 6D extended built-in tools into `registry`.
pub fn register_extended_tools(
    registry: &ToolRegistry,
    deps: ExtendedToolDeps,
) -> Result<Vec<String>> {
    let cdp = Arc::new(BrowserCdpConfig::new(deps.browser_cdp_ws_url));
    let vault = Arc::new(BrowserVaultStore::new(
        deps.browser_vault_path,
        &deps.browser_vault_passphrase,
    ));
    let kanban_store = Arc::new(KanbanStore::new(deps.kanban_db_path));
    let desktop_bridge: Arc<dyn DesktopUiBridge> = deps
        .desktop_bridge
        .unwrap_or_else(|| Arc::new(LocalDesktopUiBridge::new()));

    let mut tools: Vec<Arc<dyn Tool>> = vec![
        // cronjob (1)
        Arc::new(CronjobManageTool::new(deps.cron_store)),
        // code_execution (1)
        Arc::new(ExecuteCodeTool::new(deps.backend)),
        // vision / video (2)
        Arc::new(VisionAnalyzeTool::new(deps.auxiliary_llm.clone())),
        Arc::new(VideoAnalyzeTool::new(deps.auxiliary_llm)),
        // image_gen / video_gen (2)
        Arc::new(ImageGenerateTool::new(
            deps.image_api_base_url,
            deps.image_api_key,
            deps.media_output_dir.clone(),
        )),
        Arc::new(VideoGenerateTool::new(
            deps.video_api_base_url,
            deps.video_api_key,
            deps.media_output_dir.clone(),
        )),
        // tts (1)
        Arc::new(TextToSpeechTool::new(
            deps.tts_api_base_url,
            deps.tts_api_key,
            deps.media_output_dir,
        )),
        // browser (4)
        Arc::new(BrowserExecTool::new(Arc::clone(&cdp))),
        Arc::new(BrowserCdpTool::new(Arc::clone(&cdp))),
        Arc::new(BrowserDialogTool::new(cdp)),
        Arc::new(BrowserVaultTool::new(vault)),
        // computer_use (1)
        Arc::new(ComputerUseTool::new(
            deps.cua_driver_url,
            deps.cua_api_token,
        )),
        // connections / catalog (2)
        Arc::new(ManageConnectionsTool::new(Arc::clone(
            &deps.connectors_store,
        ))),
        Arc::new(ManageCatalogTool::new(deps.connectors_store)),
        // discord / discord_admin (2)
        Arc::new(DiscordTool::new(
            deps.discord_api_base_url.clone(),
            deps.discord_bot_token.clone(),
        )),
        Arc::new(DiscordAdminTool::new(
            deps.discord_api_base_url,
            deps.discord_bot_token,
        )),
    ];

    // kanban (15)
    tools.extend(build_all_kanban_tools(kanban_store));
    // project + onboarding + desktop_ui (13)
    tools.extend(build_all_desktop_tools(desktop_bridge));

    let mut names = Vec::with_capacity(tools.len());
    for tool in tools {
        let name = tool.name().to_string();
        let deferred = name == "browser_vault";
        registry.register(tool, deferred, true)?;
        names.push(name);
    }
    Ok(names)
}

/// Register all 60 built-in Hermes tools (16 core + 44 extended) into `registry`.
pub fn register_all_builtin_tools(
    registry: &ToolRegistry,
    core: CoreToolDeps,
    extended: ExtendedToolDeps,
) -> Result<Vec<String>> {
    let mut names = register_core_tools(registry, core)?;
    names.extend(register_extended_tools(registry, extended)?);
    Ok(names)
}

/// Discover, compile, and register all valid WASM plugins from `dir` into `registry` (Fase 14).
pub fn register_wasm_plugins_from_dir(
    registry: &ToolRegistry,
    dir: &std::path::Path,
) -> Result<Vec<String>> {
    let mut registered = Vec::new();
    for adapter in hermes_wasm::WasmPluginLoader::load_dir(dir)
        .into_iter()
        .flatten()
    {
        let name = adapter.name().to_string();
        registry.register(Arc::new(adapter), false, true)?;
        registered.push(name);
    }
    Ok(registered)
}

/// Replace `session_search` in `registry` with an instance wired to a custom `SemanticMemoryIndex`
/// (e.g. `OpenAiCompatEmbeddingProvider` or custom RRF weights from `cfg.extensions.semantic`).
pub fn register_semantic_search_tool(
    registry: &ToolRegistry,
    db: Arc<hermes_memory::sqlite::SessionDb>,
    auxiliary_llm: Option<Arc<dyn hermes_types::traits::AuxiliaryLlm>>,
    index: Arc<hermes_memory::semantic::SemanticMemoryIndex>,
) -> Result<()> {
    let tool = SessionSearchTool::new(db, auxiliary_llm).with_semantic_index(index);
    registry.register(Arc::new(tool), false, true)
}

/// Replace `web_search` in `registry` with `.env`-sourced `SEARXNG_URL` & `TAVILY_API_KEY` (Wave 5 Bug #4).
pub fn register_web_search_with_env(
    registry: &ToolRegistry,
    searxng_url: Option<String>,
    tavily_api_key: Option<String>,
) -> Result<()> {
    let tool = WebSearchTool::new(searxng_url).with_tavily_api_key(tavily_api_key);
    registry.register(Arc::new(tool), false, true)
}
