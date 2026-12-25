//! `hermes` CLI binary entrypoint (Fase 7A: full 71 subcommand tree, 87 slash commands,
//! 9 built-in skins, interactive OAuth, 5 provider transports, and all 60 built-in tools).

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use hermes_cli::build_transport;
use hermes_cli::cli::{Cli, Commands};
use hermes_cli::skins::{TerminalPolarity, resolve_skin};
use hermes_cli::slash::{SlashOutcome, SlashSessionState, dispatch_slash_command};
use hermes_cli::subcommands::execute_subcommand;
use hermes_core::agent::{AIAgent, AgentConfig};
use hermes_core::subagents::LocalSubagentRunner;
use hermes_memory::files::MemoryStore;
use hermes_memory::skills::{SkillSearchRoot, SkillTier, discover_skills};
use hermes_memory::sqlite::SessionDb;
use hermes_sandbox::local::LocalBackend;
use hermes_tools::approval::{ApprovalMode, HermesApprovalGate};
use hermes_tools::builtin::connectors::ConnectorsStore;
use hermes_tools::builtin::todo::TodoStore;
use hermes_tools::builtin::{CoreToolDeps, ExtendedToolDeps, register_all_builtin_tools};
use hermes_tools::mcp::McpManager;
use hermes_tools::registry::ToolRegistry;
use hermes_types::config::{HermesConfig, load_dotenv_file};
use hermes_types::paths::HermesPaths;
use hermes_types::traits::ToolDispatcher;
use hermes_types::wire::ReasoningEffort;
use parking_lot::Mutex;

async fn run_cli(cli: Cli) -> Result<(), String> {
    let paths = HermesPaths::resolve(cli.profile.as_deref())
        .map_err(|e| format!("failed to resolve Hermes paths: {e}"))?;
    let mut cfg = HermesConfig::load(&paths).map_err(|e| format!("failed to load config: {e}"))?;

    // Dispatch any non-chat subcommand directly without spinning up full agent loop.
    if let Some(ref cmd) = cli.command
        && !matches!(cmd, Commands::Chat { .. })
    {
        let out = Box::pin(execute_subcommand(cmd, &paths, &mut cfg)).await?;
        if !out.is_empty() {
            println!("{out}");
        }
        return Ok(());
    }

    let dotenv = load_dotenv_file(&paths.env_path()).unwrap_or_default();
    let model = cli.model.unwrap_or_else(|| cfg.model.default.clone());
    let reasoning = cli
        .reasoning
        .as_deref()
        .and_then(ReasoningEffort::parse_str);
    let enabled_toolsets = if cli.toolsets.is_empty() {
        vec!["hermes-cli".to_string()]
    } else {
        cli.toolsets.clone()
    };

    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let transport = build_transport(
        &cfg,
        cli.provider.as_deref(),
        cli.base_url.as_deref(),
        &dotenv,
    )?;

    let db = Arc::new(
        SessionDb::open(paths.state_db_path(), &cfg.database)
            .map_err(|e| format!("failed to open state.db: {e}"))?,
    );
    let mut mem_store = MemoryStore::new(
        paths.memories_dir(),
        cfg.memory.memory_char_limit,
        cfg.memory.user_char_limit,
    );
    let _ = mem_store.load_from_disk();
    let shared_memory = Arc::new(Mutex::new(mem_store.clone()));

    let skills_create_dir = cfg
        .skills
        .create_dir
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.skills_dir());
    let skill_roots = vec![
        SkillSearchRoot {
            tier: SkillTier::Project,
            path: cwd.join(".hermes").join("skills"),
        },
        SkillSearchRoot {
            tier: SkillTier::Local,
            path: paths.skills_dir(),
        },
        SkillSearchRoot {
            tier: SkillTier::CreateDir,
            path: skills_create_dir.clone(),
        },
    ];
    let skills_map = discover_skills(&skill_roots).unwrap_or_default();

    let backend = Arc::new(LocalBackend::new(&cwd));
    let yolo = cli.yolo || cli.oneshot.is_some();
    let mut approvals_cfg = cfg.approvals.clone();
    if yolo {
        approvals_cfg.mode = Some("yolo".to_string());
    }
    let approval_gate = Arc::new(HermesApprovalGate::from_config(&approvals_cfg, None, None));
    if yolo {
        approval_gate.set_mode(ApprovalMode::Yolo);
    }

    let agent_cfg = AgentConfig {
        model: model.clone(),
        platform: "cli".to_string(),
        cwd: cwd.clone(),
        enabled_toolsets: enabled_toolsets.clone(),
        context_length: cfg.model.context_length.unwrap_or(200_000) as usize,
        max_tokens: Some(8192),
        temperature: None,
        reasoning_effort: reasoning,
        streaming: cfg.model.streaming,
        max_iterations: None,
        run_budget_seconds: None,
        is_subagent: false,
        compression: cfg.compression.clone(),
        memory_nudge_interval: cfg.memory.nudge_interval,
        skill_nudge_interval: cfg.skills.creation_nudge_interval,
    };

    let registry = Arc::new(ToolRegistry::new());
    registry.set_approval_gate(approval_gate.clone());

    let subagent_runner = Arc::new(LocalSubagentRunner::new(
        cfg.delegation.clone(),
        agent_cfg.clone(),
        Arc::clone(&transport),
        Some(Arc::clone(&registry) as Arc<dyn ToolDispatcher>),
        None,
    ));

    register_all_builtin_tools(
        &registry,
        CoreToolDeps {
            backend: Arc::clone(&backend) as Arc<dyn hermes_sandbox::TerminalBackend>,
            memory: Arc::clone(&shared_memory),
            session_db: Arc::clone(&db),
            skill_roots,
            skills_create_dir,
            guard_agent_created_skills: cfg.skills.guard_agent_created,
            approval_gate: Some(approval_gate.clone()),
            subagent_runner: Some(subagent_runner),
            auxiliary_llm: None,
            clarify_handler: None,
            todo_store: Arc::new(TodoStore::new()),
            web_search_base_url: None,
        },
        ExtendedToolDeps {
            backend: backend as Arc<dyn hermes_sandbox::TerminalBackend>,
            auxiliary_llm: None,
            cron_store: Some(Arc::new(hermes_gateway::cron::store::FileCronStore::new(
                paths.cron_dir(),
            )) as Arc<dyn hermes_types::traits::CronStore>),
            media_output_dir: paths.home().join("cache").join("media"),
            image_api_base_url: None,
            image_api_key: None,
            video_api_base_url: None,
            video_api_key: None,
            tts_api_base_url: None,
            tts_api_key: None,
            browser_cdp_ws_url: None,
            browser_vault_path: paths.home().join("browser_vault.json"),
            browser_vault_passphrase: "hermes-local-vault".to_string(),
            cua_driver_url: None,
            cua_api_token: None,
            connectors_store: Arc::new(ConnectorsStore::new()),
            discord_api_base_url: None,
            discord_bot_token: None,
            kanban_db_path: paths.home().join("kanban.json"),
            desktop_bridge: None,
        },
    )
    .map_err(|e| format!("failed to register built-in tools: {e}"))?;

    let mcp_manager = McpManager::new();
    for (srv_name, srv_cfg) in &cfg.mcp_servers {
        if !srv_cfg.enabled {
            continue;
        }
        mcp_manager.add_server(srv_name.clone(), srv_cfg.clone());
        if mcp_manager.connect_server(srv_name).await.is_ok() {
            let _ = mcp_manager.register_into_registry(srv_name, &registry, None);
        }
    }

    let mut agent = AIAgent::new(agent_cfg, transport, None)
        .with_tool_dispatcher(Arc::clone(&registry) as Arc<dyn ToolDispatcher>)
        .with_session_db(Arc::clone(&db))
        .with_memory_store(mem_store)
        .with_skills(skills_map);

    if cfg.extensions.budget.enabled
        && let Ok(guard) =
            hermes_memory::budget::BudgetGuard::new(Arc::clone(&db), cfg.extensions.budget.clone())
    {
        agent = agent.with_budget_guard(Arc::new(guard));
    }

    db.create_session(
        &agent.session_id,
        "cli",
        Some("cli"),
        None,
        None,
        Some(model.as_str()),
        None,
        None,
    )
    .map_err(|e| format!("failed to create session in state.db: {e}"))?;

    // Single-shot mode (`-z` or `hermes chat -q "..."`).
    let single_query = cli.oneshot.or(match cli.command {
        Some(Commands::Chat { query }) => query,
        _ => None,
    });

    if let Some(prompt) = single_query {
        let outcome = agent
            .run_conversation(&prompt)
            .await
            .map_err(|e| format!("agent run failed: {e}"))?;
        println!("{}", outcome.final_text);
        mcp_manager.shutdown_all().await;
        return Ok(());
    }

    // Interactive REPL mode with full 87-command slash dispatcher + skins.
    let skin = resolve_skin(Some(&cfg.display.skin), TerminalPolarity::Dark);
    println!(
        "{} (Rust v{}) — model: {} | skin: {} | session: {}",
        skin.agent_name,
        env!("CARGO_PKG_VERSION"),
        agent.config.model,
        skin.name,
        agent.session_id
    );
    println!("Type /help for all 87 slash commands, or /quit to exit.\n");

    let interrupts = Arc::clone(&agent.interrupts);
    tokio::spawn(async move {
        while tokio::signal::ctrl_c().await.is_ok() {
            interrupts.interrupt(Some("Ctrl+C"), false).await;
        }
    });

    let active_defs = registry
        .get_definitions(&agent.config.enabled_toolsets)
        .await
        .unwrap_or_default();
    let mut slash_state = SlashSessionState {
        session_id: agent.session_id.clone(),
        model: agent.config.model.clone(),
        reasoning: agent
            .config
            .reasoning_effort
            .map(|r| r.as_str().to_string()),
        skin: skin.name.clone(),
        yolo,
        statusbar: true,
        timestamps: false,
        verbose_level: "new".to_string(),
        paused: false,
        muted: false,
        message_count: 0,
        active_tools: active_defs.into_iter().map(|d| d.name).collect(),
        queued_prompts: Vec::new(),
        steered_prompts: Vec::new(),
    };

    // Launch native `ratatui` TUI when `--tui` is passed (unless `--cli` explicitly forces REPL).
    let use_tui = cli.tui
        || (!cli.cli_mode
            && cfg
                .display
                .interface
                .as_deref()
                .is_some_and(|i| i.eq_ignore_ascii_case("tui")));
    if use_tui {
        let res =
            hermes_cli::tui::run_interactive_tui(&mut agent, Some(&cfg.display.skin), slash_state)
                .await;
        mcp_manager.shutdown_all().await;
        return res;
    }

    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else {
            break;
        };
        let input = line.trim();
        if input.is_empty() {
            continue;
        }

        slash_state.message_count = agent.messages.len();
        if let Some(outcome) = dispatch_slash_command(input, &mut slash_state) {
            match outcome {
                SlashOutcome::Exit => {
                    println!("{}", skin.goodbye);
                    break;
                }
                SlashOutcome::ClearHistory => {
                    agent.messages.clear();
                    println!("Started fresh conversation context.");
                    continue;
                }
                SlashOutcome::CompactNow => {
                    println!("Context compaction requested.");
                    continue;
                }
                SlashOutcome::UndoTurns(n) => {
                    let drop_count = (n * 2).min(agent.messages.len());
                    let new_len = agent.messages.len().saturating_sub(drop_count);
                    agent.messages.truncate(new_len);
                    println!("Undid {n} turn(s).");
                    continue;
                }
                SlashOutcome::StopTurn => {
                    agent.interrupts.interrupt(Some("/stop"), false).await;
                    println!("Stopped active turn.");
                    continue;
                }
                SlashOutcome::Output(text) => {
                    agent.config.model = slash_state.model.clone();
                    agent.config.reasoning_effort = slash_state
                        .reasoning
                        .as_deref()
                        .and_then(ReasoningEffort::parse_str);
                    if slash_state.yolo {
                        approval_gate.set_mode(ApprovalMode::Yolo);
                    }
                    println!("{text}");
                    continue;
                }
                SlashOutcome::ForwardAsPrompt(prompt) => {
                    match agent.run_conversation(&prompt).await {
                        Ok(out) => println!("\n{}\n", out.final_text),
                        Err(e) => eprintln!("\n[error] {e}\n"),
                    }
                }
            }
            let _ = stdout.flush();
            continue;
        }

        match agent.run_conversation(input).await {
            Ok(outcome) => {
                println!("\n{}\n", outcome.final_text);
            }
            Err(e) => {
                eprintln!("\n[error] {e}\n");
            }
        }
        let _ = stdout.flush();
    }

    mcp_manager.shutdown_all().await;
    Ok(())
}

fn main() -> ExitCode {
    let builder = std::thread::Builder::new()
        .name("hermes-main".to_string())
        .stack_size(8 * 1024 * 1024);
    let handle = builder.spawn(|| {
        let cli = Cli::parse();
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_stack_size(8 * 1024 * 1024)
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                eprintln!("error: failed to start async runtime: {e}");
                return ExitCode::FAILURE;
            }
        };
        match rt.block_on(Box::pin(run_cli(cli))) {
            Ok(()) => ExitCode::SUCCESS,
            Err(msg) => {
                eprintln!("error: {msg}");
                ExitCode::FAILURE
            }
        }
    });
    match handle {
        Ok(h) => h.join().unwrap_or(ExitCode::FAILURE),
        Err(e) => {
            eprintln!("error: failed to spawn main thread: {e}");
            ExitCode::FAILURE
        }
    }
}
