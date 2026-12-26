//! `hermes` CLI binary entrypoint (Wave 2A: unified production agent builder, global `.env`
//! loading, 60 built-in tools, MCP, WASM plugins, ModelRouter, BudgetGuard, SemanticMemoryIndex,
//! replay recording, and structured redacted `stderr` observability).

use std::io::{self, BufRead, Write};
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use hermes_cli::agent_factory::{
    ProductionAgentOptions, build_production_agent, hydrate_session_messages,
    maybe_run_post_turn_curator,
};
use hermes_cli::cli::{Cli, Commands};
use hermes_cli::merged_env_map;
use hermes_cli::skins::{TerminalPolarity, resolve_skin};
use hermes_cli::slash::{SlashOutcome, SlashSessionState, apply_slash_runtime};
use hermes_cli::subcommands::execute_subcommand;
use hermes_cli::tui::{TuiApprovalPrompter, TuiModalRequest};
use hermes_tools::approval::{ApprovalMode, InteractivePrompter};
use hermes_types::config::HermesConfig;
use hermes_types::paths::HermesPaths;
use hermes_types::redaction::log_stderr;
use hermes_types::traits::ToolDispatcher;
use hermes_types::wire::ReasoningEffort;
use tokio::sync::mpsc;

async fn run_cli(cli: Cli) -> Result<(), String> {
    let paths = HermesPaths::resolve(cli.profile.as_deref())
        .map_err(|e| format!("failed to resolve Hermes paths: {e}"))?;
    let mut cfg = HermesConfig::load(&paths).map_err(|e| format!("failed to load config: {e}"))?;

    // Dispatch any non-chat subcommand (subcommands read merged_env_map(&paths) for `$HERMES_HOME/.env`).
    if let Some(ref cmd) = cli.command
        && !matches!(cmd, Commands::Chat { .. })
    {
        let out = Box::pin(execute_subcommand(cmd, &paths, &mut cfg)).await?;
        if !out.is_empty() {
            println!("{out}");
        }
        return Ok(());
    }

    let dotenv = merged_env_map(&paths);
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
    let yolo = cli.yolo || cli.oneshot.is_some();

    let single_query = cli.oneshot.or(match cli.command {
        Some(Commands::Chat { query }) => query,
        _ => None,
    });
    let use_tui = single_query.is_none()
        && (cli.tui
            || (!cli.cli_mode
                && cfg
                    .display
                    .interface
                    .as_deref()
                    .is_some_and(|i| i.eq_ignore_ascii_case("tui"))));

    let (prompter_override, modal_rx): (
        Option<Arc<dyn InteractivePrompter>>,
        Option<mpsc::UnboundedReceiver<TuiModalRequest>>,
    ) = if use_tui {
        let (tx, rx) = mpsc::unbounded_channel();
        (Some(Arc::new(TuiApprovalPrompter::new(tx))), Some(rx))
    } else {
        (None, None)
    };

    let built = build_production_agent(ProductionAgentOptions {
        paths: paths.clone(),
        cfg: cfg.clone(),
        dotenv,
        platform: "cli".to_string(),
        session_id: cli
            .resume
            .clone()
            .filter(|s| !s.eq_ignore_ascii_case("latest")),
        model_override: Some(model.clone()),
        provider_override: cli.provider.clone(),
        base_url_override: cli.base_url.clone(),
        reasoning_override: reasoning,
        enabled_toolsets,
        yolo,
        telemetry: None,
        approval_queue: None,
        approval_notifier: None,
        shared_mcp: None,
        prompter_override,
        desktop_bridge: None,
        skill_filter: (!cli.skills.is_empty()).then_some(cli.skills.clone()),
    })
    .await?;

    let mut agent = built.agent;
    if cli.resume.is_some() || cli.continue_session.is_some() {
        hydrate_session_messages(
            &mut agent,
            &built.db,
            cli.resume.as_deref(),
            cli.continue_session.as_deref(),
        );
    }

    log_stderr(
        "INFO",
        "cli",
        &format!(
            "ready model={} provider={} tools={} session={} resumed_msgs={}",
            agent.config.model,
            cli.provider.as_deref().unwrap_or(&cfg.model.provider),
            built.registered_tools_count,
            agent.session_id,
            agent.messages.len()
        ),
    );

    let registry = built.registry;
    let approval_gate = built.approval_gate;
    let mcp_manager = built.mcp_manager;

    // Single-shot mode (`-z` or `hermes chat -q "..."`).
    if let Some(prompt) = single_query {
        let outcome = agent
            .run_conversation(&prompt)
            .await
            .map_err(|e| format!("agent run failed: {e}"))?;
        maybe_run_post_turn_curator(&outcome, &paths, None);
        println!("{}", outcome.final_text);
        mcp_manager.shutdown_all().await;
        return Ok(());
    }

    // Interactive REPL / TUI state with full slash dispatcher + skins.
    let skin = resolve_skin(Some(&cfg.display.skin), TerminalPolarity::Dark);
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
    if use_tui {
        let skin_name = cfg.display.skin.clone();
        let res = hermes_cli::tui::run_interactive_tui(
            agent,
            paths,
            cfg,
            approval_gate,
            Some(&skin_name),
            slash_state,
            modal_rx,
        )
        .await;
        mcp_manager.shutdown_all().await;
        return res;
    }

    println!(
        "{} (Rust v{}) — model: {} | skin: {} | session: {}",
        skin.agent_name,
        env!("CARGO_PKG_VERSION"),
        agent.config.model,
        skin.name,
        agent.session_id
    );
    println!("Type /help for slash commands, or /quit to exit.\n");

    let interrupts = Arc::clone(&agent.interrupts);
    tokio::spawn(async move {
        while tokio::signal::ctrl_c().await.is_ok() {
            interrupts.interrupt(Some("Ctrl+C"), false).await;
        }
    });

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
        if let Some(outcome) = apply_slash_runtime(
            input,
            &mut slash_state,
            &mut agent,
            &paths,
            &mut cfg,
            &approval_gate,
        )
        .await
        {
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
                SlashOutcome::CompactNow => match agent.compact_now().await {
                    Ok((before, after)) => {
                        println!("Compacted context: {before} -> {after} messages.");
                    }
                    Err(e) => eprintln!("[error] compaction failed: {e}"),
                },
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
                SlashOutcome::Steer(msg) => {
                    agent.interrupts.steer(msg.clone());
                    println!("Steered turn with: {msg}");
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
                    } else {
                        approval_gate.set_mode(ApprovalMode::Manual);
                    }
                    if !text.is_empty() {
                        println!("{text}");
                    }
                    continue;
                }
                SlashOutcome::ForwardAsPrompt(prompt) => {
                    match agent.run_conversation(&prompt).await {
                        Ok(out) => {
                            if !slash_state.muted {
                                println!("\n{}\n", out.final_text);
                            }
                        }
                        Err(e) => eprintln!("\n[error] {e}\n"),
                    }
                }
            }
            let _ = stdout.flush();
            continue;
        }

        if slash_state.paused {
            println!("[paused] New prompts paused. Run `/pause off` to resume.");
            continue;
        }

        match agent.run_conversation(input).await {
            Ok(outcome) => {
                maybe_run_post_turn_curator(&outcome, &paths, None);
                if !slash_state.muted {
                    if slash_state.timestamps {
                        let ts = chrono::Local::now().format("%H:%M");
                        println!("\n[{ts}] {}\n", outcome.final_text);
                    } else {
                        println!("\n{}\n", outcome.final_text);
                    }
                }
            }
            Err(e) => {
                eprintln!("\n[error] {e}\n");
            }
        }
        while !slash_state.queued_prompts.is_empty() {
            let next = slash_state.queued_prompts.remove(0);
            match agent.run_conversation(&next).await {
                Ok(out) if !slash_state.muted => println!("\n[queued] {}\n", out.final_text),
                Ok(_) => {}
                Err(e) => eprintln!("\n[queued error] {e}\n"),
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
