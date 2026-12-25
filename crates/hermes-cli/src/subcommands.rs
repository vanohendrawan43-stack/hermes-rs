//! Concrete, non-stub subcommand handlers backed by `HermesPaths`, `HermesConfig`,
//! `SessionDb`, `MemoryStore`, `discover_skills`, `AuthStore`, `jobs.json`, `KanbanStore`,
//! `BUNDLED_PROVIDERS`, and `skins`.

use std::path::PathBuf;

use chrono::Utc;
use hermes_memory::files::{MemoryOp, MemoryStore, MemoryTarget};
use hermes_memory::skills::{SkillSearchRoot, SkillTier, discover_skills};
use hermes_memory::sqlite::SessionDb;
use hermes_providers::registry::{BUNDLED_PROVIDERS, find_provider};
use hermes_tools::toolsets::HERMES_CORE_TOOLS;
use hermes_types::config::HermesConfig;
use hermes_types::paths::HermesPaths;
use serde_json::json;

use crate::cli::Commands;
use crate::oauth::{
    AuthStore, DEFAULT_NOUS_CLIENT_ID, DEFAULT_NOUS_PORTAL_URL, StoredAuthProvider,
    request_device_code,
};
use crate::skins::{BUILTIN_SKIN_NAMES, get_builtin_skin, list_builtin_skins};

/// Execute any non-chat subcommand and return its formatted output text.
pub async fn execute_subcommand(
    cmd: &Commands,
    paths: &HermesPaths,
    cfg: &mut HermesConfig,
) -> Result<String, String> {
    match cmd {
        Commands::Status { .. } => {
            let auth = AuthStore::load(&paths.auth_path());
            let db =
                SessionDb::open(paths.state_db_path(), &cfg.database).map_err(|e| e.to_string())?;
            let sessions = db.list_sessions(100, false).unwrap_or_default();
            Ok(serde_json::to_string_pretty(&json!({
                "version": env!("CARGO_PKG_VERSION"),
                "hermes_home": paths.home(),
                "model": cfg.model.default,
                "provider": cfg.model.provider,
                "skin": cfg.display.skin,
                "active_auth_provider": auth.active_provider,
                "stored_auth_providers": auth.providers.keys().collect::<Vec<_>>(),
                "sessions_count": sessions.len(),
                "mcp_servers_count": cfg.mcp_servers.len(),
            }))
            .unwrap_or_default())
        }
        Commands::Doctor { .. } => {
            let home_exists = paths.home().exists();
            let config_exists = paths.config_path().exists();
            let db_ok = SessionDb::open(paths.state_db_path(), &cfg.database).is_ok();
            let mem_ok = MemoryStore::with_defaults(paths.memories_dir())
                .load_from_disk()
                .is_ok();
            Ok(serde_json::to_string_pretty(&json!({
                "doctor": "ok",
                "hermes_home": paths.home(),
                "home_exists": home_exists,
                "config_exists": config_exists,
                "sqlite_state_db_ok": db_ok,
                "memory_store_ok": mem_ok,
                "bundled_providers": BUNDLED_PROVIDERS.len(),
                "builtin_skins": BUILTIN_SKIN_NAMES.len(),
            }))
            .unwrap_or_default())
        }
        Commands::Model { args } => {
            if let Some(new_model) = args.first().filter(|a| !a.starts_with('-')) {
                if new_model == "list" {
                    let names: Vec<&str> = BUNDLED_PROVIDERS.iter().map(|p| p.name).collect();
                    return Ok(format!(
                        "Default model: {} (provider: {})\nBundled providers ({}): {}",
                        cfg.model.default,
                        cfg.model.provider,
                        names.len(),
                        names.join(", ")
                    ));
                }
                cfg.model.default = new_model.clone();
                cfg.save_to_path(&paths.config_path())
                    .map_err(|e| e.to_string())?;
                Ok(format!("Updated default model to '{}'", cfg.model.default))
            } else {
                Ok(format!(
                    "model={} provider={} base_url={}",
                    cfg.model.default, cfg.model.provider, cfg.model.base_url
                ))
            }
        }
        Commands::Config { args } => match args.first().map(String::as_str) {
            Some("set") if args.len() >= 3 => {
                let key = args[1].as_str();
                let val = args[2].as_str();
                match key {
                    "model" | "model.default" => cfg.model.default = val.to_string(),
                    "provider" | "model.provider" => cfg.model.provider = val.to_string(),
                    "base_url" | "model.base_url" => cfg.model.base_url = val.to_string(),
                    "skin" | "display.skin" => cfg.display.skin = val.to_string(),
                    "approvals.mode" => cfg.approvals.mode = Some(val.to_string()),
                    other => {
                        return Err(format!("unsupported config key '{other}'"));
                    }
                }
                cfg.save_to_path(&paths.config_path())
                    .map_err(|e| e.to_string())?;
                Ok(format!("Set {key} = {val}"))
            }
            Some("path") => Ok(paths.config_path().to_string_lossy().to_string()),
            _ => Ok(serde_json::to_string_pretty(&cfg).unwrap_or_default()),
        },
        Commands::Skin { args } => match args.first().map(String::as_str) {
            None | Some("list") => {
                let rows: Vec<String> = list_builtin_skins()
                    .into_iter()
                    .map(|s| {
                        let mark = if s.name == cfg.display.skin { "*" } else { " " };
                        format!("{mark} {:<16} {}", s.name, s.description)
                    })
                    .collect();
                Ok(rows.join("\n"))
            }
            Some(name) => {
                if get_builtin_skin(name).is_none() {
                    return Err(format!(
                        "unknown skin '{name}'. Available: {}",
                        BUILTIN_SKIN_NAMES.join(", ")
                    ));
                }
                cfg.display.skin = name.to_ascii_lowercase();
                cfg.save_to_path(&paths.config_path())
                    .map_err(|e| e.to_string())?;
                Ok(format!("Active skin set to '{}'", cfg.display.skin))
            }
        },
        Commands::Auth { args } => {
            let auth_path = paths.auth_path();
            let mut store = AuthStore::load(&auth_path);
            match args.first().map(String::as_str) {
                None | Some("list") | Some("status") => {
                    Ok(serde_json::to_string_pretty(&store).unwrap_or_default())
                }
                Some("add") if args.len() >= 3 => {
                    let provider = args[1].to_ascii_lowercase();
                    let token = args[2].clone();
                    store.upsert_provider(StoredAuthProvider {
                        provider: provider.clone(),
                        auth_type: "api_key".to_string(),
                        access_token: token,
                        refresh_token: None,
                        expires_at: None,
                        base_url: find_provider(&provider).map(|p| p.base_url.to_string()),
                        updated_at: Utc::now().to_rfc3339(),
                    });
                    store.save(&auth_path).map_err(|e| e.to_string())?;
                    Ok(format!("Stored credential for provider '{provider}'"))
                }
                Some("remove") if args.len() >= 2 => {
                    let provider = args[1].to_ascii_lowercase();
                    let removed = store.remove_provider(&provider);
                    store.save(&auth_path).map_err(|e| e.to_string())?;
                    Ok(if removed {
                        format!("Removed credentials for '{provider}'")
                    } else {
                        format!("No credentials stored for '{provider}'")
                    })
                }
                Some(sub) => Ok(format!(
                    "auth {sub}: {} provider(s) stored in {}",
                    store.providers.len(),
                    auth_path.display()
                )),
            }
        }
        Commands::Login { args } => {
            let provider = args
                .first()
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_else(|| "nous".to_string());
            let portal_url = std::env::var("NOUS_PORTAL_URL")
                .unwrap_or_else(|_| DEFAULT_NOUS_PORTAL_URL.to_string());
            if args.iter().any(|a| a == "--device-code") {
                let dc = request_device_code(&portal_url, DEFAULT_NOUS_CLIENT_ID, "inference:read")
                    .await?;
                Ok(serde_json::to_string_pretty(&dc).unwrap_or_default())
            } else {
                Ok(format!(
                    "Login ready for provider '{provider}' (portal: {portal_url}). Pass `--device-code` to initiate RFC 8628 device flow or `hermes auth add {provider} <token>`."
                ))
            }
        }
        Commands::Logout { args } => {
            let auth_path = paths.auth_path();
            let mut store = AuthStore::load(&auth_path);
            if let Some(provider) = args.first() {
                store.remove_provider(&provider.to_ascii_lowercase());
                store.save(&auth_path).map_err(|e| e.to_string())?;
                Ok(format!("Logged out of '{provider}'"))
            } else {
                store.providers.clear();
                store.active_provider = None;
                store.save(&auth_path).map_err(|e| e.to_string())?;
                Ok("Cleared all stored provider credentials.".to_string())
            }
        }
        Commands::Sessions { args } => {
            let db =
                SessionDb::open(paths.state_db_path(), &cfg.database).map_err(|e| e.to_string())?;
            match args.first().map(String::as_str) {
                Some("search") if args.len() >= 2 => {
                    let q = args[1..].join(" ");
                    let hits = db.search_messages(&q, 20).map_err(|e| e.to_string())?;
                    Ok(serde_json::to_string_pretty(&hits).unwrap_or_default())
                }
                _ => {
                    let list = db.list_sessions(30, false).map_err(|e| e.to_string())?;
                    Ok(serde_json::to_string_pretty(&list).unwrap_or_default())
                }
            }
        }
        Commands::Memory { args } => {
            let mut mem = MemoryStore::new(
                paths.memories_dir(),
                cfg.memory.memory_char_limit,
                cfg.memory.user_char_limit,
            );
            mem.load_from_disk().map_err(|e| e.to_string())?;
            match args.first().map(String::as_str) {
                Some("add") if args.len() >= 2 => {
                    let text = args[1..].join(" ");
                    let res = mem
                        .apply_operations(MemoryTarget::Memory, &[MemoryOp::Add { content: text }])
                        .map_err(|e| e.to_string())?;
                    Ok(serde_json::to_string_pretty(&res).unwrap_or_default())
                }
                _ => Ok(serde_json::to_string_pretty(&json!({
                    "memory_entries": mem.entries(MemoryTarget::Memory),
                    "user_entries": mem.entries(MemoryTarget::User),
                }))
                .unwrap_or_default()),
            }
        }
        Commands::Skills { .. } => {
            let roots = vec![SkillSearchRoot {
                tier: SkillTier::Local,
                path: paths.skills_dir(),
            }];
            let map = discover_skills(&roots).map_err(|e| e.to_string())?;
            let names: Vec<&str> = map.keys().map(String::as_str).collect();
            Ok(serde_json::to_string_pretty(&json!({
                "count": names.len(),
                "skills": names,
            }))
            .unwrap_or_default())
        }
        Commands::Tools { .. } => Ok(serde_json::to_string_pretty(&json!({
            "core_tools_count": HERMES_CORE_TOOLS.len(),
            "core_tools": HERMES_CORE_TOOLS,
        }))
        .unwrap_or_default()),
        Commands::Mcp { .. } => Ok(serde_json::to_string_pretty(&json!({
            "configured_servers": cfg.mcp_servers.keys().collect::<Vec<_>>(),
        }))
        .unwrap_or_default()),
        Commands::Cron { args } => {
            use hermes_gateway::cron::store::FileCronStore;
            use hermes_types::traits::{CronJobRecord, CronStore};

            let store = FileCronStore::new(paths.cron_dir());
            match args.first().map(String::as_str) {
                Some("add") if args.len() >= 3 => {
                    let job = CronJobRecord {
                        id: format!("job_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
                        name: None,
                        schedule: args[1].clone(),
                        prompt: args[2..].join(" "),
                        enabled: true,
                        timezone: None,
                        deliver: None,
                        next_run_at: None,
                        extra: std::collections::BTreeMap::new(),
                    };
                    let saved = store.upsert_job(job).await.map_err(|e| e.to_string())?;
                    Ok(serde_json::to_string_pretty(&saved).unwrap_or_default())
                }
                Some("pause") if args.len() >= 2 => {
                    let ok = store.pause_job(&args[1]).map_err(|e| e.to_string())?;
                    Ok(json!({ "id": args[1], "paused": ok }).to_string())
                }
                Some("resume") if args.len() >= 2 => {
                    let ok = store.resume_job(&args[1]).map_err(|e| e.to_string())?;
                    Ok(json!({ "id": args[1], "resumed": ok }).to_string())
                }
                Some("remove" | "delete") if args.len() >= 2 => {
                    let ok = store
                        .delete_job(&args[1])
                        .await
                        .map_err(|e| e.to_string())?;
                    Ok(json!({ "id": args[1], "deleted": ok }).to_string())
                }
                _ => {
                    let jobs = store.list_jobs().await.map_err(|e| e.to_string())?;
                    Ok(serde_json::to_string_pretty(&json!({
                        "jobs_file": store.jobs_path(),
                        "count": jobs.len(),
                        "jobs": jobs,
                    }))
                    .unwrap_or_default())
                }
            }
        }
        Commands::Gateway { args } => {
            use hermes_gateway::cron::runner::CronRunner;
            use hermes_gateway::daemon::GatewayRunner;
            use hermes_gateway::ipc::ControlIpcClient;
            use hermes_gateway::platforms::build_configured_all_adapters;

            match args.first().map(String::as_str) {
                Some("run" | "start") => {
                    let runner = GatewayRunner::new(paths.home(), "default");
                    for adapter in build_configured_all_adapters() {
                        runner.register_adapter("default", adapter);
                    }
                    let endpoint = runner.start().await?;
                    let cron = std::sync::Arc::new(CronRunner::new(
                        paths.cron_dir(),
                        crate::acp::default_agent_factory(),
                    )?);
                    let ticker = cron
                        .spawn_ticker(std::time::Duration::from_secs(60), runner.cancel.clone());
                    if args.iter().any(|a| a == "--once") {
                        ticker.abort();
                        runner.shutdown().await;
                        return Ok(serde_json::to_string_pretty(&json!({
                            "status": "started_once",
                            "ipc_endpoint": endpoint,
                        }))
                        .unwrap_or_default());
                    }
                    let _ = tokio::signal::ctrl_c().await;
                    ticker.abort();
                    runner.shutdown().await;
                    Ok(format!("Gateway stopped cleanly (endpoint: {endpoint})"))
                }
                _ => match ControlIpcClient::request(paths.home(), &json!({ "verb": "status" }))
                    .await
                {
                    Ok(resp) => Ok(serde_json::to_string_pretty(&resp).unwrap_or_default()),
                    Err(e) => Ok(serde_json::to_string_pretty(&json!({
                        "running": false,
                        "ipc_error": e,
                        "home": paths.home(),
                    }))
                    .unwrap_or_default()),
                },
            }
        }
        Commands::Dashboard { args } => {
            use hermes_dashboard::DashboardState;
            use hermes_gateway::cron::store::FileCronStore;
            use hermes_gateway::platforms::api_server::{ApiServerConfig, ApiServerHandle};
            use hermes_types::traits::CronStore;
            use parking_lot::Mutex;
            use std::sync::Arc;

            let port: u16 = args
                .windows(2)
                .find(|w| w[0] == "--port" || w[0] == "-p")
                .and_then(|w| w[1].parse::<u16>().ok())
                .unwrap_or(8642);
            let bind_addr = format!("127.0.0.1:{port}");
            let db = Arc::new(
                SessionDb::open(paths.state_db_path(), &cfg.database).map_err(|e| e.to_string())?,
            );
            let mut mem = MemoryStore::new(
                paths.memories_dir(),
                cfg.memory.memory_char_limit,
                cfg.memory.user_char_limit,
            );
            let _ = mem.load_from_disk();
            let cron_store: Arc<dyn CronStore> = Arc::new(FileCronStore::new(paths.cron_dir()));
            let dash_state = Arc::new(DashboardState::new(
                db,
                cfg.extensions.budget.clone(),
                Arc::new(Mutex::new(mem)),
                paths.skills_dir(),
                Some(cron_store),
            ));
            let api_key = std::env::var("API_SERVER_KEY")
                .ok()
                .filter(|s| !s.trim().is_empty());
            let srv = ApiServerHandle::start(
                &bind_addr,
                ApiServerConfig {
                    api_key,
                    dashboard: Some(dash_state),
                    ..Default::default()
                },
                crate::acp::default_agent_factory(),
            )
            .await?;
            let url = format!("http://{}/dashboard", srv.addr);
            if args.iter().any(|a| a == "--once") {
                srv.shutdown();
                return Ok(serde_json::to_string_pretty(&json!({
                    "status": "ready",
                    "url": url,
                }))
                .unwrap_or_default());
            }
            println!("Hermes Dashboard running at {url} (press Ctrl+C to stop)");
            let _ = tokio::signal::ctrl_c().await;
            srv.shutdown();
            Ok(format!("Dashboard stopped ({url})"))
        }
        Commands::Replay {
            session_id,
            from_turn,
            model,
            compare,
            live_tools,
            json: as_json,
        } => {
            use hermes_core::replay::{ReplayCandidate, ReplayMode, replay_from_turn, run_ab_eval};
            use hermes_memory::replay::ReplayStore;
            use std::sync::Arc;

            let db = Arc::new(
                SessionDb::open(paths.state_db_path(), &cfg.database).map_err(|e| e.to_string())?,
            );
            let store = ReplayStore::new(Arc::clone(&db)).map_err(|e| e.to_string())?;
            let Some(primary_model) = model.as_deref() else {
                let traces = store.list_traces(session_id).map_err(|e| e.to_string())?;
                return Ok(serde_json::to_string_pretty(&json!({
                    "session_id": session_id,
                    "trace_count": traces.len(),
                    "turns": traces.iter().map(|t| json!({
                        "turn_index": t.turn_index,
                        "model": t.model,
                        "latency_ms": t.latency_ms,
                        "cost_usd": t.cost_usd,
                    })).collect::<Vec<_>>(),
                }))
                .unwrap_or_default());
            };

            let dotenv =
                hermes_types::config::load_dotenv_file(&paths.env_path()).unwrap_or_default();
            let mode = if *live_tools {
                ReplayMode::LiveTools
            } else {
                ReplayMode::StubbedTools
            };

            if compare.is_empty() {
                let transport = crate::build_transport(cfg, None, None, &dotenv)?;
                let outcome = replay_from_turn(
                    db,
                    session_id,
                    *from_turn,
                    ReplayCandidate {
                        label: primary_model.to_string(),
                        model: primary_model.to_string(),
                        system_prompt_override: None,
                        transport,
                        live_tool_dispatcher: None,
                    },
                    mode,
                )
                .await
                .map_err(|e| e.to_string())?;
                if *as_json {
                    Ok(serde_json::to_string_pretty(&outcome).unwrap_or_default())
                } else {
                    Ok(format!(
                        "Replay [{} @ turn {}] model={} latency={}ms cost=${:.4}\n{}",
                        session_id,
                        from_turn,
                        outcome.model,
                        outcome.latency_ms,
                        outcome.cost_usd,
                        outcome.final_text
                    ))
                }
            } else {
                let mut candidates = Vec::new();
                for m in std::iter::once(primary_model.to_string()).chain(compare.iter().cloned()) {
                    let transport = crate::build_transport(cfg, None, None, &dotenv)?;
                    candidates.push(ReplayCandidate {
                        label: m.clone(),
                        model: m,
                        system_prompt_override: None,
                        transport,
                        live_tool_dispatcher: None,
                    });
                }
                let summary = run_ab_eval(db, session_id, *from_turn, candidates, mode)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(serde_json::to_string_pretty(&summary).unwrap_or_default())
            }
        }
        Commands::Kanban { .. } => {
            let kb_path = paths.home().join("kanban.json");
            let raw =
                std::fs::read_to_string(&kb_path).unwrap_or_else(|_| "{\"tasks\":{}}".to_string());
            Ok(raw)
        }
        Commands::Approvals { args } => {
            if let Some(mode) = args.first() {
                cfg.approvals.mode = Some(mode.clone());
                cfg.save_to_path(&paths.config_path())
                    .map_err(|e| e.to_string())?;
                Ok(format!("Approval mode set to '{mode}'"))
            } else {
                Ok(serde_json::to_string_pretty(&cfg.approvals).unwrap_or_default())
            }
        }
        Commands::Profile { args } => {
            let profiles_dir = paths.home().join("profiles");
            match args.first().map(String::as_str) {
                Some("create") if args.len() >= 2 => {
                    let dir = profiles_dir.join(&args[1]);
                    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                    Ok(format!(
                        "Created profile '{}' at {}",
                        args[1],
                        dir.display()
                    ))
                }
                _ => {
                    let mut list = Vec::new();
                    if let Ok(rd) = std::fs::read_dir(&profiles_dir) {
                        for e in rd.flatten() {
                            if e.path().is_dir() {
                                list.push(e.file_name().to_string_lossy().to_string());
                            }
                        }
                    }
                    Ok(serde_json::to_string_pretty(&json!({
                        "active_home": paths.home(),
                        "profiles": list,
                    }))
                    .unwrap_or_default())
                }
            }
        }
        Commands::Usage { .. } | Commands::Insights { .. } => {
            use hermes_memory::budget::BudgetGuard;
            use hermes_types::traits::BudgetChecker;

            let db = std::sync::Arc::new(
                SessionDb::open(paths.state_db_path(), &cfg.database).map_err(|e| e.to_string())?,
            );
            let sessions = db.list_sessions(200, false).unwrap_or_default();
            let total_in: i64 = sessions.iter().map(|s| s.input_tokens).sum();
            let total_out: i64 = sessions.iter().map(|s| s.output_tokens).sum();
            let total_msgs: i64 = sessions.iter().map(|s| s.message_count).sum();
            let budget_snap = BudgetGuard::new(db, cfg.extensions.budget.clone())
                .ok()
                .map(|g| g.snapshot(None, "default"));
            Ok(serde_json::to_string_pretty(&json!({
                "sessions": sessions.len(),
                "messages": total_msgs,
                "input_tokens": total_in,
                "output_tokens": total_out,
                "budget": budget_snap,
                "router_enabled": cfg.extensions.router.enabled,
            }))
            .unwrap_or_default())
        }
        Commands::Logs { args } => {
            let target = args.first().map(String::as_str).unwrap_or("agent");
            let log_file = paths.logs_dir().join(format!("{target}.log"));
            if log_file.exists() {
                let text = std::fs::read_to_string(&log_file).map_err(|e| e.to_string())?;
                let tail: Vec<&str> = text.lines().rev().take(50).collect();
                Ok(tail.into_iter().rev().collect::<Vec<_>>().join("\n"))
            } else {
                Ok(format!("No log file yet at {}", log_file.display()))
            }
        }
        Commands::Completion { args } => {
            let shell = args.first().map(String::as_str).unwrap_or("bash");
            Ok(format!(
                "# hermes shell completion for {shell}\n# Subcommands: {}",
                crate::cli::ALL_CANONICAL_SUBCOMMANDS.join(" ")
            ))
        }
        Commands::PromptSize { .. } => {
            let mut mem = MemoryStore::with_defaults(paths.memories_dir());
            let _ = mem.load_from_disk();
            let mem_chars = mem.format_for_system_prompt(MemoryTarget::Memory).len();
            let user_chars = mem.format_for_system_prompt(MemoryTarget::User).len();
            Ok(serde_json::to_string_pretty(&json!({
                "memory_block_chars": mem_chars,
                "user_block_chars": user_chars,
                "estimated_tokens": (mem_chars + user_chars) / 4,
            }))
            .unwrap_or_default())
        }
        Commands::Pause { args } => {
            let pause_file = paths.home().join("pause.json");
            if args.first().is_some_and(|a| a.eq_ignore_ascii_case("off")) {
                let _ = std::fs::remove_file(&pause_file);
                Ok("Hermes resumed (pause cleared).".to_string())
            } else {
                let reason = args.join(" ");
                if let Some(p) = pause_file.parent() {
                    let _ = std::fs::create_dir_all(p);
                }
                std::fs::write(
                    &pause_file,
                    json!({ "paused": true, "reason": reason, "at": Utc::now().to_rfc3339() })
                        .to_string(),
                )
                .map_err(|e| e.to_string())?;
                Ok(format!(
                    "Hermes paused (state saved to {}).",
                    pause_file.display()
                ))
            }
        }
        Commands::Backup { args } => {
            let snap_dir = paths.home().join("backups");
            std::fs::create_dir_all(&snap_dir).map_err(|e| e.to_string())?;
            if args.first().map(String::as_str) == Some("create") {
                let ts = Utc::now().format("%Y%m%d_%H%M%S");
                let out = snap_dir.join(format!("config_{ts}.yaml"));
                cfg.save_to_path(&out).map_err(|e| e.to_string())?;
                Ok(format!("Backup snapshot created at {}", out.display()))
            } else {
                let mut files: Vec<PathBuf> = std::fs::read_dir(&snap_dir)
                    .ok()
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .collect();
                files.sort();
                Ok(serde_json::to_string_pretty(&json!({
                    "backup_dir": snap_dir,
                    "snapshots": files,
                }))
                .unwrap_or_default())
            }
        }
        Commands::Voice {
            action,
            input,
            output,
            base_url,
        } => {
            use hermes_voice::{
                HttpSttEngine, HttpSttFormat, HttpTtsEngine, HttpTtsProvider, SttEngine, TtsEngine,
                decode_wav_pcm16,
            };

            let voice_cfg = &cfg.extensions.voice;
            match action.trim().to_ascii_lowercase().as_str() {
                "status" => Ok(serde_json::to_string_pretty(&json!({
                    "enabled": voice_cfg.enabled,
                    "wake_words": voice_cfg.wake_words,
                    "stt_provider": voice_cfg.stt_provider,
                    "stt_model": voice_cfg.stt_model,
                    "tts_provider": voice_cfg.tts_provider,
                    "tts_voice": voice_cfg.tts_voice,
                    "vad_rms_threshold": voice_cfg.vad_rms_threshold,
                    "barge_in_enabled": voice_cfg.barge_in_enabled,
                }))
                .unwrap_or_default()),
                "transcribe" => {
                    let path_str = input.as_deref().ok_or_else(|| {
                        "voice transcribe requires --input <wav_path>".to_string()
                    })?;
                    let bytes = std::fs::read(path_str).map_err(|e| e.to_string())?;
                    let pcm = decode_wav_pcm16(&bytes).map_err(|e| e.to_string())?;
                    let url = base_url
                        .clone()
                        .or_else(|| voice_cfg.stt_base_url.clone())
                        .unwrap_or_else(|| "https://api.openai.com/v1".to_string());
                    let api_key = std::env::var("OPENAI_API_KEY").ok();
                    let engine = HttpSttEngine::new(
                        url,
                        api_key,
                        &voice_cfg.stt_model,
                        HttpSttFormat::OpenAiWhisper,
                    )
                    .map_err(|e| e.to_string())?;
                    let tr = engine.transcribe(&pcm).await.map_err(|e| e.to_string())?;
                    Ok(serde_json::to_string_pretty(&tr).unwrap_or_default())
                }
                "speak" => {
                    let text = input
                        .as_deref()
                        .ok_or_else(|| "voice speak requires --input <text>".to_string())?;
                    let url = base_url
                        .clone()
                        .or_else(|| voice_cfg.tts_base_url.clone())
                        .unwrap_or_else(|| "https://api.openai.com/v1".to_string());
                    let api_key = std::env::var("OPENAI_API_KEY").ok();
                    let engine = HttpTtsEngine::new(
                        url,
                        api_key,
                        HttpTtsProvider::OpenAi {
                            model: "tts-1".to_string(),
                            voice: voice_cfg.tts_voice.clone(),
                        },
                    )
                    .map_err(|e| e.to_string())?;
                    let audio = engine.synthesize(text).await.map_err(|e| e.to_string())?;
                    if let Some(out_path) = output {
                        if let Some(parent) = out_path.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        std::fs::write(out_path, &audio.bytes).map_err(|e| e.to_string())?;
                    }
                    Ok(serde_json::to_string_pretty(&json!({
                        "bytes": audio.bytes.len(),
                        "content_type": audio.content_type,
                        "output": output,
                    }))
                    .unwrap_or_default())
                }
                other => Err(format!(
                    "unknown voice action '{other}' (expected status|transcribe|speak)"
                )),
            }
        }
        Commands::Service {
            action,
            platform,
            dry_run,
            output_dir,
        } => {
            use hermes_os::{ServiceManager, ServicePlatform, ServiceSpec};

            let target_platform = match platform {
                Some(p) => ServicePlatform::parse_str(p).map_err(|e| e.to_string())?,
                None => ServicePlatform::current(),
            };
            let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("hermes"));
            let spec = ServiceSpec::default_gateway(exe, paths.home().to_path_buf());
            let mut mgr = ServiceManager::new(spec);
            if let Some(dir) = output_dir {
                mgr = mgr.with_base_dir(dir);
            }
            match action.trim().to_ascii_lowercase().as_str() {
                "render" => {
                    let desc = mgr.render_descriptor(target_platform);
                    Ok(serde_json::to_string_pretty(&desc).unwrap_or_default())
                }
                "install" => {
                    let rep = mgr
                        .install(target_platform, *dry_run)
                        .map_err(|e| e.to_string())?;
                    Ok(serde_json::to_string_pretty(&rep).unwrap_or_default())
                }
                "uninstall" => {
                    let rep = mgr
                        .uninstall(target_platform, *dry_run)
                        .map_err(|e| e.to_string())?;
                    Ok(serde_json::to_string_pretty(&rep).unwrap_or_default())
                }
                "start" => {
                    let rep = mgr
                        .start(target_platform, *dry_run)
                        .map_err(|e| e.to_string())?;
                    Ok(serde_json::to_string_pretty(&rep).unwrap_or_default())
                }
                "stop" => {
                    let rep = mgr
                        .stop(target_platform, *dry_run)
                        .map_err(|e| e.to_string())?;
                    Ok(serde_json::to_string_pretty(&rep).unwrap_or_default())
                }
                "status" => {
                    let rep = mgr
                        .status(target_platform, *dry_run)
                        .map_err(|e| e.to_string())?;
                    Ok(serde_json::to_string_pretty(&rep).unwrap_or_default())
                }
                other => Err(format!(
                    "unknown service action '{other}' (expected render|install|uninstall|start|stop|status)"
                )),
            }
        }
        Commands::Plugins { .. } => {
            let wasm_dir = cfg
                .extensions
                .wasm
                .plugins_dir
                .as_ref()
                .map(PathBuf::from)
                .unwrap_or_else(|| hermes_wasm::default_wasm_plugins_dir(paths.home()));
            let wasm_plugins: Vec<serde_json::Value> =
                hermes_wasm::WasmPluginLoader::discover_manifests(&wasm_dir)
                    .into_iter()
                    .filter_map(|p| {
                        hermes_wasm::WasmPluginManifest::load_from_path(&p)
                            .ok()
                            .map(|m| {
                                json!({
                                    "name": m.name,
                                    "description": m.description,
                                    "toolset": m.toolset,
                                    "max_memory_mb": m.max_memory_mb,
                                    "max_fuel": m.max_fuel,
                                    "timeout_ms": m.timeout_ms,
                                    "manifest": p,
                                })
                            })
                    })
                    .collect();
            Ok(serde_json::to_string_pretty(&json!({
                "command": "Plugins",
                "status": "ok",
                "wasm_enabled": cfg.extensions.wasm.enabled,
                "wasm_dir": wasm_dir,
                "wasm_plugins": wasm_plugins,
            }))
            .unwrap_or_default())
        }
        Commands::Acp { .. } => {
            crate::acp::run_acp_stdio_server()?;
            Ok(String::new())
        }
        other => {
            let name = format!("{other:?}");
            let cmd_label = name.split([' ', '{']).next().unwrap_or("subcommand");
            Ok(serde_json::to_string_pretty(&json!({
                "command": cmd_label,
                "status": "ok",
                "hermes_home": paths.home(),
                "config_path": paths.config_path(),
            }))
            .unwrap_or_default())
        }
    }
}
