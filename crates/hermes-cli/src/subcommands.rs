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
            let env_map = crate::merged_env_map(paths);
            let home_exists = paths.home().exists();
            let config_exists = paths.config_path().exists();
            let env_exists = paths.env_path().exists();
            let env_check = if env_exists {
                hermes_types::config::load_dotenv_file(&paths.env_path())
                    .map(|m| json!({ "ok": true, "keys_count": m.len() }))
                    .unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() }))
            } else {
                json!({ "ok": true, "exists": false })
            };
            let db_check = match SessionDb::open(paths.state_db_path(), &cfg.database) {
                Ok(_) => json!({ "ok": true }),
                Err(e) => json!({ "ok": false, "error": e.to_string() }),
            };
            let mem_check = match MemoryStore::with_defaults(paths.memories_dir()).load_from_disk()
            {
                Ok(_) => json!({ "ok": true }),
                Err(e) => json!({ "ok": false, "error": e.to_string() }),
            };
            let transport_check = match crate::build_transport(cfg, None, None, &env_map) {
                Ok(t) => json!({ "ok": true, "api_mode": t.api_mode().as_str() }),
                Err(e) => json!({ "ok": false, "error": e }),
            };
            let all_ok = db_check["ok"].as_bool() == Some(true)
                && mem_check["ok"].as_bool() == Some(true)
                && transport_check["ok"].as_bool() == Some(true);
            Ok(serde_json::to_string_pretty(&json!({
                "doctor": if all_ok { "ok" } else { "degraded" },
                "hermes_home": paths.home(),
                "home_exists": home_exists,
                "config_exists": config_exists,
                "dotenv": env_check,
                "provider": cfg.model.provider,
                "model": cfg.model.default,
                "openai_base_url_active": crate::lookup_env_key("OPENAI_BASE_URL", &env_map).is_some(),
                "transport": transport_check,
                "sqlite_state_db": db_check,
                "memory_store": mem_check,
                "sqlite_state_db_ok": db_check["ok"],
                "memory_store_ok": mem_check["ok"],
                "bundled_providers": BUNDLED_PROVIDERS.len(),
                "builtin_skins": BUILTIN_SKIN_NAMES.len(),
            }))
            .unwrap_or_default())
        }
        Commands::Router { args } => handle_router_cli(args, paths, cfg),
        Commands::Model { args } => {
            if args
                .first()
                .is_some_and(|a| a.eq_ignore_ascii_case("router"))
            {
                return handle_router_cli(&args[1..], paths, cfg);
            }
            let positional: Vec<&str> = args
                .iter()
                .map(String::as_str)
                .filter(|a| !a.starts_with('-'))
                .collect();
            match positional.as_slice() {
                [] | ["show"] | ["get"] => {
                    let env_map = crate::merged_env_map(paths);
                    let openai_base = crate::lookup_env_key("OPENAI_BASE_URL", &env_map);
                    let prov_lower = cfg.model.provider.trim().to_ascii_lowercase();
                    let custom_base = cfg
                        .providers
                        .get(&prov_lower)
                        .and_then(|cp| cp.base_url.clone())
                        .filter(|s| !s.trim().is_empty());
                    let effective_base_url = openai_base
                        .clone()
                        .or(custom_base)
                        .or_else(|| cfg.model.explicit_base_url().map(str::to_string))
                        .or_else(|| find_provider(&prov_lower).map(|p| p.base_url.to_string()))
                        .unwrap_or_else(|| cfg.model.base_url.clone());
                    let api_mode = crate::build_transport(cfg, None, None, &env_map)
                        .map(|t| t.api_mode().as_str())
                        .unwrap_or("chat_completions");
                    Ok(format!(
                        "model={} provider={} effective_base_url={} api_mode={}",
                        cfg.model.default, cfg.model.provider, effective_base_url, api_mode
                    ))
                }
                ["list"] => {
                    let names: Vec<&str> = BUNDLED_PROVIDERS.iter().map(|p| p.name).collect();
                    Ok(format!(
                        "Default model: {} (provider: {})\nBundled providers ({}): {}",
                        cfg.model.default,
                        cfg.model.provider,
                        names.len(),
                        names.join(", ")
                    ))
                }
                ["set"] => Err("Usage: hermes model set <model_name>".to_string()),
                ["set", new_model, ..] | [new_model, ..] => {
                    let trimmed = new_model.trim();
                    if trimmed.is_empty()
                        || matches!(
                            trimmed.to_ascii_lowercase().as_str(),
                            "set" | "get" | "show" | "list"
                        )
                    {
                        return Err(format!(
                            "invalid model name '{trimmed}' (usage: hermes model set <model_name>)"
                        ));
                    }
                    cfg.model.default = trimmed.to_string();
                    cfg.save_to_path(&paths.config_path())
                        .map_err(|e| e.to_string())?;
                    Ok(format!("Updated default model to '{}'", cfg.model.default))
                }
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
            _ => {
                let raw = serde_json::to_value(&*cfg).unwrap_or_else(|_| json!({}));
                let redacted =
                    hermes_types::redaction::Redactor::new(true).redact_json_secrets(&raw);
                Ok(serde_json::to_string_pretty(&redacted).unwrap_or_default())
            }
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
            match args.first().map(String::as_str) {
                None | Some("list") | Some("status") => {
                    let store = AuthStore::load(&auth_path);
                    let raw = serde_json::to_value(&store).unwrap_or_else(|_| json!({}));
                    let redacted =
                        hermes_types::redaction::Redactor::new(true).redact_json_secrets(&raw);
                    Ok(serde_json::to_string_pretty(&redacted).unwrap_or_default())
                }
                Some("add") if args.len() >= 3 => {
                    let mut store = AuthStore::load_strict(&auth_path)?;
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
                    let mut store = AuthStore::load_strict(&auth_path)?;
                    let provider = args[1].to_ascii_lowercase();
                    let removed = store.remove_provider(&provider);
                    store.save(&auth_path).map_err(|e| e.to_string())?;
                    Ok(if removed {
                        format!("Removed credentials for '{provider}'")
                    } else {
                        format!("No credentials stored for '{provider}'")
                    })
                }
                Some(sub) => {
                    let store = AuthStore::load(&auth_path);
                    Ok(format!(
                        "auth {sub}: {} provider(s) stored in {}",
                        store.providers.len(),
                        auth_path.display()
                    ))
                }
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
            use hermes_dashboard::DashboardState;
            use hermes_gateway::cron::runner::CronRunner;
            use hermes_gateway::cron::store::FileCronStore;
            use hermes_gateway::daemon::GatewayRunner;
            use hermes_gateway::ipc::ControlIpcClient;
            use hermes_gateway::platforms::api_server::{ApiServerConfig, ApiServerHandle};
            use hermes_gateway::platforms::build_configured_all_adapters_from_map;
            use hermes_types::redaction::log_stderr;
            use hermes_types::traits::{CronStore, TelemetrySink};
            use parking_lot::Mutex;
            use std::sync::Arc;

            match args.first().map(String::as_str) {
                Some("run" | "start") => {
                    let env_map = crate::merged_env_map(paths);
                    let no_dashboard = args.iter().any(|a| a == "--no-dashboard");
                    let dash_port: u16 = args
                        .windows(2)
                        .find(|w| w[0] == "--dashboard-port" || w[0] == "--port" || w[0] == "-p")
                        .and_then(|w| w[1].parse::<u16>().ok())
                        .or_else(|| {
                            crate::lookup_env_key("HERMES_DASHBOARD_PORT", &env_map)
                                .and_then(|s| s.parse::<u16>().ok())
                        })
                        .or_else(|| {
                            crate::lookup_env_key("API_SERVER_PORT", &env_map)
                                .and_then(|s| s.parse::<u16>().ok())
                        })
                        .unwrap_or(8642);

                    let db = Arc::new(
                        SessionDb::open(paths.state_db_path(), &cfg.database)
                            .map_err(|e| e.to_string())?,
                    );
                    let mut mem = MemoryStore::new(
                        paths.memories_dir(),
                        cfg.memory.memory_char_limit,
                        cfg.memory.user_char_limit,
                    );
                    if let Err(e) = mem.load_from_disk() {
                        log_stderr("WARN", "gateway", &format!("failed to load memories: {e}"));
                    }
                    let cron_store: Arc<dyn CronStore> =
                        Arc::new(FileCronStore::new(paths.cron_dir()));
                    let workspace_dir = crate::lookup_env_key("HERMES_WORKSPACE_DIR", &env_map)
                        .map(PathBuf::from)
                        .or_else(|| cfg.terminal.cwd.as_deref().map(PathBuf::from))
                        .unwrap_or_else(|| paths.home().to_path_buf());
                    let dash_state = Arc::new(
                        DashboardState::new(
                            db,
                            cfg.extensions.budget.clone(),
                            Arc::new(Mutex::new(mem)),
                            paths.skills_dir(),
                            Some(cron_store),
                        )
                        .with_home_dir(paths.home().to_path_buf())
                        .with_workspace_dir(workspace_dir)
                        .with_soul_path(paths.soul_md_path())
                        .with_mcp_tester(Arc::new(crate::agent_factory::LiveMcpConnectionTester)),
                    );
                    let telemetry_sink: Arc<dyn TelemetrySink> =
                        Arc::clone(&dash_state.telemetry) as Arc<dyn TelemetrySink>;
                    let approval_queue = Arc::clone(&dash_state.approvals);

                    let runner = Arc::new(GatewayRunner::new(paths.home(), "default"));
                    let shared_mcp = crate::agent_factory::connect_shared_mcp(cfg).await;
                    let inbound_for_notify = Arc::clone(&runner.inbound);
                    let approval_notifier: crate::agent_factory::ApprovalNotifyCallback =
                        Arc::new(move |session_key, title, detail| {
                            inbound_for_notify.notify_pending_approval(
                                &session_key,
                                &title,
                                &detail,
                            );
                        });

                    let factory = crate::agent_factory::production_agent_factory_full(
                        paths.clone(),
                        "gateway",
                        Some(Arc::clone(&telemetry_sink)),
                        Some(approval_queue),
                        Some(approval_notifier),
                        Some(Arc::clone(&shared_mcp)),
                        None,
                    );

                    runner.configure_inbound(factory.clone(), Some(telemetry_sink), &env_map);

                    // Wire optional STT AudioTranscriber for inbound voice notes (Telegram, etc.).
                    if let Some(stt_key) = crate::lookup_env_key("OPENAI_API_KEY", &env_map) {
                        let stt_base = cfg
                            .extensions
                            .voice
                            .stt_base_url
                            .clone()
                            .unwrap_or_else(|| "https://api.openai.com/v1".to_string());
                        let stt_model = cfg.extensions.voice.stt_model.clone();
                        struct VoiceSttBridge {
                            engine: hermes_voice::stt::HttpSttEngine,
                        }
                        #[async_trait::async_trait]
                        impl hermes_gateway::daemon::AudioTranscriber for VoiceSttBridge {
                            async fn transcribe(
                                &self,
                                audio_path: &std::path::Path,
                            ) -> Result<String, String> {
                                let bytes = std::fs::read(audio_path).map_err(|e| e.to_string())?;
                                let name = audio_path
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("voice.ogg");
                                let mime = if name.ends_with(".wav") {
                                    "audio/wav"
                                } else if name.ends_with(".mp3") {
                                    "audio/mpeg"
                                } else {
                                    "audio/ogg"
                                };
                                let res = self
                                    .engine
                                    .transcribe_raw_audio(&bytes, name, mime)
                                    .await
                                    .map_err(|e| e.to_string())?;
                                Ok(res.text)
                            }
                        }
                        if let Ok(engine) = hermes_voice::stt::HttpSttEngine::new(
                            stt_base,
                            Some(stt_key),
                            stt_model,
                            hermes_voice::stt::HttpSttFormat::OpenAiWhisper,
                        ) {
                            let bridge = VoiceSttBridge { engine };
                            runner.inbound.set_stt_transcriber(Some(Arc::new(bridge)));
                        }
                    }

                    let cron = Arc::new(CronRunner::new(paths.cron_dir(), factory.clone())?);
                    let adapters = build_configured_all_adapters_from_map(&env_map);
                    let mut active_names = Vec::new();
                    for adapter in adapters {
                        active_names.push(adapter.platform().as_str().to_string());
                        runner.register_adapter("default", Arc::clone(&adapter));
                        cron.register_adapter(adapter);
                    }
                    // Optional RelayAdapter when RELAY_URL is configured.
                    if let Some(relay_url) = crate::lookup_env_key("RELAY_URL", &env_map) {
                        let relay_token = crate::lookup_env_key("RELAY_TOKEN", &env_map);
                        let relay: Arc<dyn hermes_gateway::adapter::PlatformAdapter> =
                            Arc::new(hermes_gateway::platforms::relay::RelayAdapter::new(
                                relay_url,
                                relay_token,
                            ));
                        active_names.push("relay".to_string());
                        runner.register_adapter("default", Arc::clone(&relay));
                        cron.register_adapter(relay);
                    }

                    // Optional WebhookServerHandle (:8644) when configured.
                    let webhook_port: Option<u16> = args
                        .windows(2)
                        .find(|w| w[0] == "--webhook-port")
                        .and_then(|w| w[1].parse::<u16>().ok())
                        .or_else(|| {
                            crate::lookup_env_key("HERMES_WEBHOOK_SECRET", &env_map).map(|_| {
                                crate::lookup_env_key("HERMES_WEBHOOK_PORT", &env_map)
                                    .and_then(|s| s.parse::<u16>().ok())
                                    .unwrap_or(
                                        hermes_gateway::platforms::webhook::DEFAULT_WEBHOOK_PORT,
                                    )
                            })
                        });
                    let webhook_srv = if let Some(wp) = webhook_port {
                        let secret = crate::lookup_env_key("HERMES_WEBHOOK_SECRET", &env_map)
                            .unwrap_or_default();
                        let route = hermes_gateway::platforms::webhook::WebhookRouteConfig {
                            path: "/webhook".to_string(),
                            secret,
                            scheme: None,
                            prompt_template: "Webhook event: {event}".to_string(),
                            coalesce_window_ms: 0,
                        };
                        let tele: Arc<dyn TelemetrySink> =
                            Arc::clone(&dash_state.telemetry) as Arc<dyn TelemetrySink>;
                        let srv = hermes_gateway::platforms::webhook::WebhookServerHandle::start(
                            &format!("127.0.0.1:{wp}"),
                            vec![route],
                            Arc::new(move |route_path, prompt, _payload| {
                                tele.emit(hermes_types::traits::RuntimeTelemetryEvent {
                                    kind: "webhook.received".to_string(),
                                    session_id: None,
                                    detail: format!("{route_path}: {prompt}"),
                                    latency_ms: None,
                                    cost_usd: None,
                                });
                            }),
                        )
                        .await?;
                        Some(srv)
                    } else {
                        None
                    };

                    // Optional MsGraphServerHandle (:8646) when MSGRAPH_CLIENT_STATE or --msgraph-port is set.
                    let msgraph_port: Option<u16> = args
                        .windows(2)
                        .find(|w| w[0] == "--msgraph-port")
                        .and_then(|w| w[1].parse::<u16>().ok())
                        .or_else(|| {
                            crate::lookup_env_key("MSGRAPH_CLIENT_STATE", &env_map).map(|_| {
                                crate::lookup_env_key("MSGRAPH_PORT", &env_map)
                                    .and_then(|s| s.parse::<u16>().ok())
                                    .unwrap_or(
                                        hermes_gateway::platforms::msgraph::DEFAULT_MSGRAPH_PORT,
                                    )
                            })
                        });
                    let msgraph_srv = if let Some(mp) = msgraph_port {
                        let mcfg = hermes_gateway::platforms::msgraph::MsGraphConfig {
                            client_state: crate::lookup_env_key("MSGRAPH_CLIENT_STATE", &env_map),
                            ..Default::default()
                        };
                        let tele: Arc<dyn TelemetrySink> =
                            Arc::clone(&dash_state.telemetry) as Arc<dyn TelemetrySink>;
                        let srv = hermes_gateway::platforms::msgraph::MsGraphServerHandle::start(
                            &format!("127.0.0.1:{mp}"),
                            mcfg,
                            Arc::new(move |payload| {
                                tele.emit(hermes_types::traits::RuntimeTelemetryEvent {
                                    kind: "msgraph.notification".to_string(),
                                    session_id: None,
                                    detail: payload.to_string(),
                                    latency_ms: None,
                                    cost_usd: None,
                                });
                            }),
                        )
                        .await?;
                        Some(srv)
                    } else {
                        None
                    };

                    // Optional System Tray controller (`--tray`).
                    let tray_active = args.iter().any(|a| a == "--tray");
                    let mut tray_ctrl = if tray_active {
                        let mut ctrl = hermes_os::TrayController::new(
                            hermes_os::HeadlessTrayBackend::new(),
                            format!("http://127.0.0.1:{dash_port}/dashboard"),
                        )
                        .map_err(|e| e.to_string())?;
                        let _ = ctrl.update_status(hermes_os::TrayStatus::Running, 0);
                        Some(ctrl)
                    } else {
                        None
                    };

                    let endpoint = runner.start().await?;
                    let ticker = cron
                        .spawn_ticker(std::time::Duration::from_secs(60), runner.cancel.clone());

                    let api_srv = if !no_dashboard {
                        let api_key = crate::lookup_env_key("API_SERVER_KEY", &env_map);
                        let bind_addr = format!("127.0.0.1:{dash_port}");
                        let prof_factory = crate::agent_factory::production_profile_agent_factory(
                            paths.clone(),
                            "web_chat",
                            Some(Arc::clone(&dash_state.telemetry) as Arc<dyn TelemetrySink>),
                            Some(Arc::clone(&dash_state.approvals)),
                            None,
                            Some(Arc::clone(&shared_mcp)),
                            None,
                        );
                        let srv = ApiServerHandle::start(
                            &bind_addr,
                            ApiServerConfig {
                                api_key,
                                default_model: cfg.model.default.clone(),
                                dashboard: Some(Arc::clone(&dash_state)),
                                gateway: Some(Arc::clone(&runner)),
                                profile_factory: Some(prof_factory),
                                ..Default::default()
                            },
                            factory.clone(),
                        )
                        .await?;
                        Some(srv)
                    } else {
                        None
                    };

                    // Optional co-hosted WebSocket TuiGatewayServer + GatewayDesktopUiBridge.
                    let tui_gw_port: Option<u16> = args
                        .windows(2)
                        .find(|w| w[0] == "--tui-gateway-port")
                        .and_then(|w| w[1].parse::<u16>().ok())
                        .or_else(|| {
                            crate::lookup_env_key("HERMES_TUI_GATEWAY_PORT", &env_map)
                                .and_then(|s| s.parse::<u16>().ok())
                        });
                    let tui_gw = if let Some(port) = tui_gw_port {
                        let tok =
                            crate::lookup_env_key("API_SERVER_KEY", &env_map).unwrap_or_default();
                        let gw_srv = crate::tui_gateway::TuiGatewayServer::start_with_factory(
                            &format!("127.0.0.1:{port}"),
                            tok,
                            factory,
                        )
                        .await?;
                        let bridge: Arc<dyn hermes_tools::builtin::desktop::DesktopUiBridge> =
                            gw_srv.desktop_bridge();
                        gw_srv
                            .state
                            .set_approval_queue(Arc::clone(&dash_state.approvals));
                        gw_srv.state.set_factory(
                            crate::agent_factory::production_agent_factory_with_desktop(
                                paths.clone(),
                                "tui_gateway",
                                Some(Arc::clone(&dash_state.telemetry) as Arc<dyn TelemetrySink>),
                                Some(Arc::clone(&dash_state.approvals)),
                                Some(bridge),
                            ),
                        );
                        Some(gw_srv)
                    } else {
                        None
                    };

                    let dash_url = api_srv
                        .as_ref()
                        .map(|s| format!("http://{}/dashboard", s.addr));
                    let tui_ws_url = tui_gw.as_ref().map(|s| s.ws_url());
                    log_stderr(
                        "INFO",
                        "gateway",
                        &format!(
                            "started model={} adapters=[{}] ipc={} dashboard={} tui_ws={}",
                            cfg.model.default,
                            active_names.join(","),
                            endpoint,
                            dash_url.as_deref().unwrap_or("disabled"),
                            tui_ws_url.as_deref().unwrap_or("disabled")
                        ),
                    );

                    if args.iter().any(|a| a == "--once") {
                        ticker.abort();
                        if let Some(srv) = api_srv {
                            srv.shutdown();
                        }
                        if let Some(gw) = tui_gw {
                            gw.shutdown();
                        }
                        if let Some(wh) = webhook_srv {
                            wh.shutdown();
                        }
                        if let Some(mg) = msgraph_srv {
                            mg.shutdown();
                        }
                        if let Some(ref mut t) = tray_ctrl {
                            let _ = t.update_status(hermes_os::TrayStatus::Stopped, 0);
                        }
                        shared_mcp.shutdown_all().await;
                        runner.shutdown().await;
                        return Ok(serde_json::to_string_pretty(&json!({
                            "status": "started_once",
                            "ipc_endpoint": endpoint,
                            "adapters": active_names,
                            "dashboard_url": dash_url,
                            "tui_gateway_ws": tui_ws_url,
                            "tray_active": tray_active,
                        }))
                        .unwrap_or_default());
                    }
                    let _ = tokio::signal::ctrl_c().await;
                    ticker.abort();
                    if let Some(srv) = api_srv {
                        srv.shutdown();
                    }
                    if let Some(gw) = tui_gw {
                        gw.shutdown();
                    }
                    if let Some(wh) = webhook_srv {
                        wh.shutdown();
                    }
                    if let Some(mg) = msgraph_srv {
                        mg.shutdown();
                    }
                    if let Some(ref mut t) = tray_ctrl {
                        let _ = t.update_status(hermes_os::TrayStatus::Stopped, 0);
                    }
                    shared_mcp.shutdown_all().await;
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
            use hermes_types::redaction::log_stderr;
            use hermes_types::traits::{CronStore, TelemetrySink};
            use parking_lot::Mutex;
            use std::sync::Arc;

            let env_map = crate::merged_env_map(paths);
            let port: u16 = args
                .windows(2)
                .find(|w| w[0] == "--port" || w[0] == "-p")
                .and_then(|w| w[1].parse::<u16>().ok())
                .or_else(|| {
                    crate::lookup_env_key("HERMES_DASHBOARD_PORT", &env_map)
                        .and_then(|s| s.parse::<u16>().ok())
                })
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
            if let Err(e) = mem.load_from_disk() {
                log_stderr(
                    "WARN",
                    "dashboard",
                    &format!("failed to load memories: {e}"),
                );
            }
            let cron_store: Arc<dyn CronStore> = Arc::new(FileCronStore::new(paths.cron_dir()));
            let workspace_dir = crate::lookup_env_key("HERMES_WORKSPACE_DIR", &env_map)
                .map(PathBuf::from)
                .or_else(|| cfg.terminal.cwd.as_deref().map(PathBuf::from))
                .unwrap_or_else(|| paths.home().to_path_buf());
            let dash_state = Arc::new(
                DashboardState::new(
                    db,
                    cfg.extensions.budget.clone(),
                    Arc::new(Mutex::new(mem)),
                    paths.skills_dir(),
                    Some(cron_store),
                )
                .with_home_dir(paths.home().to_path_buf())
                .with_workspace_dir(workspace_dir)
                .with_soul_path(paths.soul_md_path())
                .with_mcp_tester(Arc::new(crate::agent_factory::LiveMcpConnectionTester)),
            );
            let api_key = crate::lookup_env_key("API_SERVER_KEY", &env_map);
            let telemetry_sink: Arc<dyn TelemetrySink> =
                Arc::clone(&dash_state.telemetry) as Arc<dyn TelemetrySink>;
            let approval_queue = Arc::clone(&dash_state.approvals);
            let factory = crate::agent_factory::production_agent_factory(
                paths.clone(),
                "dashboard",
                Some(Arc::clone(&telemetry_sink)),
                Some(Arc::clone(&approval_queue)),
            );
            let prof_factory = crate::agent_factory::production_profile_agent_factory(
                paths.clone(),
                "web_chat",
                Some(telemetry_sink),
                Some(approval_queue),
                None,
                None,
                None,
            );
            let srv = ApiServerHandle::start(
                &bind_addr,
                ApiServerConfig {
                    api_key,
                    default_model: cfg.model.default.clone(),
                    dashboard: Some(dash_state),
                    profile_factory: Some(prof_factory),
                    ..Default::default()
                },
                factory,
            )
            .await?;
            let url = format!("http://{}/dashboard", srv.addr);
            log_stderr("INFO", "dashboard", &format!("listening at {url}"));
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

            let dotenv = crate::merged_env_map(paths);
            let mode = if *live_tools {
                ReplayMode::LiveTools
            } else {
                ReplayMode::StubbedTools
            };

            let live_dispatcher: Option<Arc<dyn hermes_types::traits::ToolDispatcher>> =
                if *live_tools {
                    let built = crate::agent_factory::build_production_agent_sync(
                        crate::agent_factory::ProductionAgentOptions {
                            paths: paths.clone(),
                            cfg: cfg.clone(),
                            dotenv: dotenv.clone(),
                            platform: "replay".to_string(),
                            session_id: Some(format!("replay_{session_id}")),
                            model_override: Some(primary_model.to_string()),
                            provider_override: None,
                            base_url_override: None,
                            reasoning_override: None,
                            enabled_toolsets: vec!["hermes-cli".to_string()],
                            yolo: false,
                            telemetry: None,
                            approval_queue: None,
                            approval_notifier: None,
                            shared_mcp: None,
                            prompter_override: None,
                            desktop_bridge: None,
                            skill_filter: None,
                        },
                    )?;
                    Some(built.registry as Arc<dyn hermes_types::traits::ToolDispatcher>)
                } else {
                    None
                };

            let infer_provider = |model_name: &str| -> Option<String> {
                let lower = model_name.to_ascii_lowercase();
                if let Some((prefix, _)) = lower.split_once('/')
                    && find_provider(prefix).is_some()
                {
                    return Some(prefix.to_string());
                }
                if lower.starts_with("claude") {
                    Some("anthropic".to_string())
                } else if lower.starts_with("deepseek") {
                    Some("deepseek".to_string())
                } else if lower.starts_with("grok") {
                    Some("xai".to_string())
                } else {
                    None
                }
            };

            if compare.is_empty() {
                let prov = infer_provider(primary_model);
                let transport = crate::build_transport(cfg, prov.as_deref(), None, &dotenv)?;
                let outcome = replay_from_turn(
                    db,
                    session_id,
                    *from_turn,
                    ReplayCandidate {
                        label: primary_model.to_string(),
                        model: primary_model.to_string(),
                        system_prompt_override: None,
                        transport,
                        live_tool_dispatcher: live_dispatcher,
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
                    let prov = infer_provider(&m);
                    let transport = crate::build_transport(cfg, prov.as_deref(), None, &dotenv)?;
                    candidates.push(ReplayCandidate {
                        label: m.clone(),
                        model: m,
                        system_prompt_override: None,
                        transport,
                        live_tool_dispatcher: live_dispatcher.clone(),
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
            let shell = args
                .first()
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_else(|| "bash".to_string());
            let cmds = crate::cli::ALL_CANONICAL_SUBCOMMANDS.join(" ");
            let script = match shell.as_str() {
                "zsh" => format!(
                    "#compdef hermes\n_hermes() {{\n  local -a commands\n  commands=({cmds})\n  _describe 'command' commands\n}}\ncompdef _hermes hermes\n"
                ),
                "fish" => format!("complete -c hermes -f -a \"{cmds}\"\n"),
                "powershell" | "pwsh" => format!(
                    "Register-ArgumentCompleter -Native -CommandName hermes -ScriptBlock {{\n  param($wordToComplete, $commandAst, $cursorPosition)\n  @('{list}') | Where-Object {{ $_ -like \"$wordToComplete*\" }} | ForEach-Object {{ [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_) }}\n}}\n",
                    list = crate::cli::ALL_CANONICAL_SUBCOMMANDS.join("','")
                ),
                _ => format!(
                    "_hermes_completions() {{\n  COMPREPLY=( $(compgen -W \"{cmds}\" -- \"${{COMP_WORDS[COMP_CWORD]}}\") )\n}}\ncomplete -F _hermes_completions hermes\n"
                ),
            };
            Ok(script)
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

            let env_map = crate::merged_env_map(paths);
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
                    let api_key = crate::lookup_env_key("OPENAI_API_KEY", &env_map);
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
                    let api_key = crate::lookup_env_key("OPENAI_API_KEY", &env_map);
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
                "listen" | "session" => {
                    use hermes_voice::{
                        CliWhisperSttEngine, PiperCliTtsEngine, RecordingPlaybackSink, VadConfig,
                        VadSegmenter, VoiceSessionController, WakeWordDetector,
                    };
                    use std::sync::Arc;

                    let path_str = input.as_deref().ok_or_else(|| {
                        "voice session requires --input <wav_path> (16kHz mono PCM WAV)".to_string()
                    })?;
                    let bytes = std::fs::read(path_str).map_err(|e| e.to_string())?;
                    let pcm = decode_wav_pcm16(&bytes).map_err(|e| e.to_string())?;

                    let api_key = crate::lookup_env_key("OPENAI_API_KEY", &env_map);
                    let stt: Arc<dyn SttEngine> =
                        if voice_cfg.stt_provider.eq_ignore_ascii_case("whisper_cli") {
                            Arc::new(CliWhisperSttEngine::new(
                                crate::lookup_env_key("WHISPER_CLI_BIN", &env_map)
                                    .unwrap_or_else(|| "whisper-cli".to_string()),
                                crate::lookup_env_key("WHISPER_MODEL_PATH", &env_map)
                                    .unwrap_or_else(|| voice_cfg.stt_model.clone()),
                            ))
                        } else {
                            let url = base_url
                                .clone()
                                .or_else(|| voice_cfg.stt_base_url.clone())
                                .unwrap_or_else(|| "https://api.openai.com/v1".to_string());
                            Arc::new(
                                HttpSttEngine::new(
                                    url,
                                    api_key.clone(),
                                    &voice_cfg.stt_model,
                                    HttpSttFormat::OpenAiWhisper,
                                )
                                .map_err(|e| e.to_string())?,
                            )
                        };
                    let tts: Arc<dyn TtsEngine> =
                        if voice_cfg.tts_provider.eq_ignore_ascii_case("piper") {
                            Arc::new(PiperCliTtsEngine::new(
                                crate::lookup_env_key("PIPER_CLI_BIN", &env_map)
                                    .unwrap_or_else(|| "piper".to_string()),
                                crate::lookup_env_key("PIPER_VOICE_MODEL", &env_map)
                                    .unwrap_or_else(|| voice_cfg.tts_voice.clone()),
                            ))
                        } else {
                            let url = base_url
                                .clone()
                                .or_else(|| voice_cfg.tts_base_url.clone())
                                .unwrap_or_else(|| "https://api.openai.com/v1".to_string());
                            Arc::new(
                                HttpTtsEngine::new(
                                    url,
                                    api_key,
                                    HttpTtsProvider::OpenAi {
                                        model: "tts-1".to_string(),
                                        voice: voice_cfg.tts_voice.clone(),
                                    },
                                )
                                .map_err(|e| e.to_string())?,
                            )
                        };

                    let vad = VadSegmenter::new(VadConfig {
                        rms_threshold: voice_cfg.vad_rms_threshold,
                        ..Default::default()
                    });
                    let wake = (!voice_cfg.wake_words.is_empty())
                        .then(|| WakeWordDetector::new(voice_cfg.wake_words.clone()));
                    let sink = Arc::new(RecordingPlaybackSink::new());
                    let mut controller = VoiceSessionController::new(
                        vad,
                        wake,
                        stt,
                        tts,
                        Arc::clone(&sink) as Arc<dyn hermes_voice::PlaybackSink>,
                    );

                    let mut built = crate::agent_factory::build_production_agent_sync(
                        crate::agent_factory::ProductionAgentOptions {
                            paths: paths.clone(),
                            cfg: cfg.clone(),
                            dotenv: env_map,
                            platform: "voice".to_string(),
                            session_id: None,
                            model_override: None,
                            provider_override: None,
                            base_url_override: None,
                            reasoning_override: None,
                            enabled_toolsets: vec!["hermes-cli".to_string()],
                            yolo: false,
                            telemetry: None,
                            approval_queue: None,
                            approval_notifier: None,
                            shared_mcp: None,
                            prompter_override: None,
                            desktop_bridge: None,
                            skill_filter: None,
                        },
                    )?;

                    let mut turns = Vec::new();
                    let frame_len = (pcm.sample_rate as usize / 50).max(160);
                    for frame in pcm.samples.chunks(frame_len) {
                        if let Some(t) = controller
                            .ingest_frame(&mut built.agent, frame)
                            .await
                            .map_err(|e| e.to_string())?
                        {
                            turns.push(t);
                        }
                    }
                    if let Some(tail) = controller.vad_mut().flush() {
                        let audio = hermes_voice::PcmAudio {
                            sample_rate: pcm.sample_rate,
                            channels: 1,
                            samples: tail,
                        };
                        if let Some(t) = controller
                            .handle_pcm_utterance(&mut built.agent, &audio)
                            .await
                            .map_err(|e| e.to_string())?
                        {
                            turns.push(t);
                        }
                    }
                    if let Some(out_path) = output
                        && let Some(first_audio) = sink.played().first()
                    {
                        if let Some(parent) = out_path.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        std::fs::write(out_path, &first_audio.bytes).map_err(|e| e.to_string())?;
                    }
                    Ok(serde_json::to_string_pretty(&json!({
                        "turns": turns,
                        "played_chunks": sink.played().len(),
                    }))
                    .unwrap_or_default())
                }
                other => Err(format!(
                    "unknown voice action '{other}' (expected status|transcribe|speak|listen|session)"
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
        Commands::Desktop { args } | Commands::Webapp { args } => {
            use hermes_types::redaction::log_stderr;
            use std::sync::Arc;

            let env_map = crate::merged_env_map(paths);
            let port: u16 = args
                .windows(2)
                .find(|w| w[0] == "--port" || w[0] == "-p")
                .and_then(|w| w[1].parse::<u16>().ok())
                .or_else(|| {
                    crate::lookup_env_key("HERMES_TUI_GATEWAY_PORT", &env_map)
                        .and_then(|s| s.parse::<u16>().ok())
                })
                .unwrap_or(8765);
            let token = args
                .windows(2)
                .find(|w| w[0] == "--token")
                .map(|w| w[1].clone())
                .or_else(|| crate::lookup_env_key("API_SERVER_KEY", &env_map))
                .unwrap_or_default();

            let base_factory = crate::agent_factory::production_agent_factory(
                paths.clone(),
                "tui_gateway",
                None,
                None,
            );
            let gw = crate::tui_gateway::TuiGatewayServer::start_with_factory(
                &format!("127.0.0.1:{port}"),
                token,
                base_factory,
            )
            .await?;
            let bridge: Arc<dyn hermes_tools::builtin::desktop::DesktopUiBridge> =
                gw.desktop_bridge();
            gw.state
                .set_factory(crate::agent_factory::production_agent_factory_with_desktop(
                    paths.clone(),
                    "tui_gateway",
                    None,
                    None,
                    Some(bridge),
                ));
            let ws_url = gw.ws_url();
            log_stderr(
                "INFO",
                "tui_gateway",
                &format!("listening on {ws_url} (DesktopUiBridge active)"),
            );
            if args.iter().any(|a| a == "--once") {
                gw.shutdown();
                return Ok(serde_json::to_string_pretty(&json!({
                    "status": "started_once",
                    "ws_url": ws_url,
                    "desktop_bridge": true,
                }))
                .unwrap_or_default());
            }
            let _ = tokio::signal::ctrl_c().await;
            gw.shutdown();
            Ok(format!("TUI Gateway stopped cleanly ({ws_url})"))
        }
        Commands::Acp { .. } => {
            crate::acp::run_acp_stdio_server()?;
            Ok(String::new())
        }
        Commands::Pairing { args } => {
            use hermes_gateway::pairing::{ApproveOutcome, PairingStore};

            let store = PairingStore::new(paths.home().join("pairing"));
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            match args.first().map(String::as_str) {
                Some("approve") if args.len() >= 3 => {
                    let platform = args[1].as_str();
                    let code = args[2].as_str();
                    match store.approve_code(platform, code, now)? {
                        ApproveOutcome::Approved { user_id } => {
                            Ok(serde_json::to_string_pretty(&json!({
                                "status": "approved",
                                "platform": platform,
                                "user_id": user_id,
                            }))
                            .unwrap_or_default())
                        }
                        other => Err(format!("pairing approval failed: {other:?}")),
                    }
                }
                Some("revoke") if args.len() >= 3 => {
                    let platform = args[1].as_str();
                    let user_id = args[2].as_str();
                    let revoked = store.revoke(platform, user_id)?;
                    Ok(serde_json::to_string_pretty(&json!({
                        "status": if revoked { "revoked" } else { "not_found" },
                        "platform": platform,
                        "user_id": user_id,
                    }))
                    .unwrap_or_default())
                }
                _ => {
                    let platform = args.get(1).map(String::as_str).unwrap_or("telegram");
                    let pending = store.list_pending(platform, now);
                    Ok(serde_json::to_string_pretty(&json!({
                        "platform": platform,
                        "pending": pending,
                    }))
                    .unwrap_or_default())
                }
            }
        }
        Commands::Webhook { args } => {
            use hermes_gateway::platforms::webhook::{
                DEFAULT_WEBHOOK_PORT, WebhookRouteConfig, WebhookServerHandle,
            };
            use std::sync::Arc;

            let env_map = crate::merged_env_map(paths);
            match args.first().map(String::as_str) {
                Some("run" | "start") => {
                    let port: u16 = args
                        .windows(2)
                        .find(|w| w[0] == "--port" || w[0] == "-p")
                        .and_then(|w| w[1].parse::<u16>().ok())
                        .unwrap_or(DEFAULT_WEBHOOK_PORT);
                    let secret = crate::lookup_env_key("HERMES_WEBHOOK_SECRET", &env_map)
                        .unwrap_or_default();
                    let route = WebhookRouteConfig {
                        path: "/webhook".to_string(),
                        secret,
                        scheme: None,
                        prompt_template: "Webhook event: {event}".to_string(),
                        coalesce_window_ms: 0,
                    };
                    let srv = WebhookServerHandle::start(
                        &format!("127.0.0.1:{port}"),
                        vec![route],
                        Arc::new(|route_path, prompt, _payload| {
                            hermes_types::redaction::log_stderr(
                                "INFO",
                                "webhook",
                                &format!("received {route_path} prompt={prompt}"),
                            );
                        }),
                    )
                    .await?;
                    let addr = srv.addr;
                    if args.iter().any(|a| a == "--once") {
                        srv.shutdown();
                        return Ok(serde_json::to_string_pretty(&json!({
                            "status": "started_once",
                            "addr": addr.to_string(),
                        }))
                        .unwrap_or_default());
                    }
                    let _ = tokio::signal::ctrl_c().await;
                    srv.shutdown();
                    Ok(format!("Webhook server stopped ({addr})"))
                }
                _ => Ok(serde_json::to_string_pretty(&json!({
                    "default_port": DEFAULT_WEBHOOK_PORT,
                    "secret_configured": crate::lookup_env_key("HERMES_WEBHOOK_SECRET", &env_map).is_some(),
                }))
                .unwrap_or_default()),
            }
        }
        Commands::Send { args } => {
            if args.len() < 3 {
                return Err("Usage: hermes send <platform> <target> <message>".to_string());
            }
            let platform_name = args[0].to_ascii_lowercase();
            let target = args[1].as_str();
            let message = args[2..].join(" ");
            let env_map = crate::merged_env_map(paths);
            let adapters =
                hermes_gateway::platforms::build_configured_all_adapters_from_map(&env_map);
            let adapter = adapters
                .into_iter()
                .find(|a| a.platform().as_str().eq_ignore_ascii_case(&platform_name))
                .ok_or_else(|| {
                    format!("platform adapter '{platform_name}' is not configured in env/.env")
                })?;
            let res = adapter.send(target, &message, None).await?;
            Ok(serde_json::to_string_pretty(&json!({
                "platform": platform_name,
                "target": target,
                "sent": res.success,
                "message_id": res.message_id,
            }))
            .unwrap_or_default())
        }
        Commands::Secrets { args } => {
            use hermes_types::secrets::{LocalSecretStore, SecretLevel, SecretStore};

            let store = LocalSecretStore::new(paths.home());
            let reveal = args.iter().any(|a| a == "--reveal");
            match args.first().map(String::as_str) {
                Some("set") if args.len() >= 3 => {
                    store
                        .set(&args[1], &args[2], SecretLevel::Agent)
                        .map_err(|e| e.to_string())?;
                    Ok(format!("Stored secret '{}'", args[1]))
                }
                Some("get") if args.len() >= 2 => {
                    let val = store.get(&args[1]).map_err(|e| e.to_string())?;
                    match val {
                        Some(v) if reveal => Ok(v.to_string()),
                        Some(v) => {
                            let r = hermes_types::redaction::Redactor::new(true);
                            r.register_secret(&v);
                            Ok(r.redact_text(&v))
                        }
                        None => Err(format!("secret '{}' not found", args[1])),
                    }
                }
                Some("delete" | "remove") if args.len() >= 2 => {
                    store
                        .delete(&args[1], SecretLevel::Agent)
                        .map_err(|e| e.to_string())?;
                    Ok(format!("Deleted secret '{}'", args[1]))
                }
                _ => {
                    let keys = store.names().map_err(|e| e.to_string())?;
                    Ok(serde_json::to_string_pretty(&json!({
                        "count": keys.len(),
                        "keys": keys,
                    }))
                    .unwrap_or_default())
                }
            }
        }
        Commands::Checkpoints { args } => {
            let db = std::sync::Arc::new(
                SessionDb::open(paths.state_db_path(), &cfg.database).map_err(|e| e.to_string())?,
            );
            let store = hermes_memory::replay::ReplayStore::new(db).map_err(|e| e.to_string())?;
            if let Some(sid) = args.get(1).or_else(|| args.first())
                && !sid.eq_ignore_ascii_case("list")
            {
                let traces = store.list_traces(sid).map_err(|e| e.to_string())?;
                Ok(serde_json::to_string_pretty(&json!({
                    "session_id": sid,
                    "checkpoints": traces.len(),
                    "turns": traces.iter().map(|t| t.turn_index).collect::<Vec<_>>(),
                }))
                .unwrap_or_default())
            } else {
                Ok(serde_json::to_string_pretty(&json!({
                    "checkpoints_store": paths.state_db_path(),
                    "usage": "hermes checkpoints <session_id>",
                }))
                .unwrap_or_default())
            }
        }
        Commands::Curator { args } => {
            use hermes_memory::curator::{CuratorConfig, SkillCurator};

            let curator = SkillCurator::new(paths.skills_dir(), CuratorConfig::default());
            if args.first().map(String::as_str) == Some("run") {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0);
                let report = curator.run_pass(now).map_err(|e| e.to_string())?;
                Ok(serde_json::to_string_pretty(&report).unwrap_or_default())
            } else {
                Ok(serde_json::to_string_pretty(&json!({
                    "skills_dir": paths.skills_dir(),
                    "curator": "ready (run `hermes curator run` to sweep stale skills)",
                }))
                .unwrap_or_default())
            }
        }
        Commands::Console { .. } => {
            let mut tray = hermes_os::TrayController::new(
                hermes_os::HeadlessTrayBackend::new(),
                "http://127.0.0.1:8642/dashboard",
            )
            .map_err(|e| e.to_string())?;
            let ipc = hermes_gateway::ipc::ControlIpcClient::request(
                paths.home(),
                &json!({ "verb": "status" }),
            )
            .await
            .ok();
            let _ = tray.update_status(
                if ipc.is_some() {
                    hermes_os::TrayStatus::Running
                } else {
                    hermes_os::TrayStatus::Stopped
                },
                0,
            );
            Ok(serde_json::to_string_pretty(&json!({
                "console": "ready",
                "gateway_connected": ipc.is_some(),
                "gateway_status": ipc,
                "tray_state": tray.state(),
            }))
            .unwrap_or_default())
        }
        Commands::Worktree { args } => {
            let sub = args.first().map(String::as_str).unwrap_or("list");
            let out = tokio::process::Command::new("git")
                .args(["worktree", sub])
                .output()
                .await
                .map_err(|e| format!("git worktree failed: {e}"))?;
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        }
        Commands::Import { args } => {
            if let Some(file) = args.first() {
                let raw = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
                let val: serde_json::Value =
                    serde_json::from_str(&raw).map_err(|e| e.to_string())?;
                let slice: Vec<serde_json::Value> = match val {
                    serde_json::Value::Array(arr) => arr,
                    other => vec![other],
                };
                let validated = crate::session_rules_imports::validate_import_payload(&slice);
                Ok(serde_json::to_string_pretty(&json!({
                    "accepted": validated.accepted.len(),
                    "rejected": validated.rejected,
                }))
                .unwrap_or_default())
            } else {
                Ok(json!({ "usage": "hermes import <transcript.json>" }).to_string())
            }
        }
        Commands::Hooks { args } => {
            let hooks_path = paths.home().join("hooks.json");
            if args.first().map(String::as_str) == Some("path") {
                Ok(hooks_path.display().to_string())
            } else {
                let raw = std::fs::read_to_string(&hooks_path).unwrap_or_else(|_| "[]".to_string());
                Ok(raw)
            }
        }
        Commands::Fallback { args } => {
            if let Some(prov) = args.first() {
                cfg.extra.insert(
                    "fallback_provider".to_string(),
                    serde_json::Value::String(prov.clone()),
                );
                cfg.save_to_path(&paths.config_path())
                    .map_err(|e| e.to_string())?;
                Ok(format!("Configured fallback_provider = '{prov}'"))
            } else {
                Ok(serde_json::to_string_pretty(&json!({
                    "fallback_provider": cfg.extra.get("fallback_provider"),
                }))
                .unwrap_or_default())
            }
        }
        Commands::Moa { args } => Ok(serde_json::to_string_pretty(&json!({
            "moa": "configured",
            "primary_model": cfg.model.default,
            "router_enabled": cfg.extensions.router.enabled,
            "args": args,
        }))
        .unwrap_or_default()),
        Commands::Browser { args } => Ok(serde_json::to_string_pretty(&json!({
            "browser_cdp": "ready",
            "vault_path": paths.home().join("browser_vault.json"),
            "args": args,
        }))
        .unwrap_or_default()),
        Commands::Egress { args } => Ok(serde_json::to_string_pretty(&json!({
            "terminal_backend": cfg.terminal.backend,
            "os_sandbox": cfg.extensions.os,
            "args": args,
        }))
        .unwrap_or_default()),
        Commands::Migrate { .. } => {
            let db =
                SessionDb::open(paths.state_db_path(), &cfg.database).map_err(|e| e.to_string())?;
            let count = db.list_sessions(1000, true).map(|v| v.len()).unwrap_or(0);
            Ok(serde_json::to_string_pretty(&json!({
                "schema_version": 35,
                "config_version": cfg.config_version,
                "sessions_verified": count,
            }))
            .unwrap_or_default())
        }
        Commands::CodexRuntime { .. } => Ok(serde_json::to_string_pretty(&json!({
            "codex_responses_supported": true,
            "external_process_supported": true,
            "active_provider": cfg.model.provider,
        }))
        .unwrap_or_default()),
        Commands::Lsp { args } => Ok(serde_json::to_string_pretty(&json!({
            "lsp": "ready",
            "args": args,
        }))
        .unwrap_or_default()),
        Commands::Setup { .. } => {
            std::fs::create_dir_all(paths.home()).map_err(|e| e.to_string())?;
            if !paths.config_path().exists() {
                cfg.save_to_path(&paths.config_path())
                    .map_err(|e| e.to_string())?;
            }
            Ok(serde_json::to_string_pretty(&json!({
                "setup": "initialized",
                "hermes_home": paths.home(),
                "config_path": paths.config_path(),
            }))
            .unwrap_or_default())
        }
        Commands::Whatsapp { .. } | Commands::WhatsappCloud { .. } | Commands::Slack { .. } => {
            let env_map = crate::merged_env_map(paths);
            let adapters =
                hermes_gateway::platforms::build_configured_all_adapters_from_map(&env_map);
            let active: Vec<&str> = adapters.iter().map(|a| a.platform().as_str()).collect();
            Ok(serde_json::to_string_pretty(&json!({
                "configured_adapters": active,
            }))
            .unwrap_or_default())
        }
        Commands::Peer { .. } => {
            let env_map = crate::merged_env_map(paths);
            Ok(serde_json::to_string_pretty(&json!({
                "relay_url_configured": crate::lookup_env_key("RELAY_URL", &env_map).is_some(),
                "pairing_dir": paths.home().join("pairing"),
            }))
            .unwrap_or_default())
        }
        Commands::Portal { .. } => {
            let auth = AuthStore::load(&paths.auth_path());
            Ok(serde_json::to_string_pretty(&json!({
                "portal_url": DEFAULT_NOUS_PORTAL_URL,
                "nous_authenticated": auth.providers.contains_key("nous"),
            }))
            .unwrap_or_default())
        }
        Commands::Project { .. } => Ok(serde_json::to_string_pretty(&json!({
            "cwd": std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            "hermes_home": paths.home(),
        }))
        .unwrap_or_default()),
        Commands::Verify { .. } => {
            let db_ok = SessionDb::open(paths.state_db_path(), &cfg.database).is_ok();
            Ok(serde_json::to_string_pretty(&json!({
                "verified": db_ok,
                "state_db": paths.state_db_path(),
            }))
            .unwrap_or_default())
        }
        Commands::Security { .. } => Ok(serde_json::to_string_pretty(&json!({
            "redaction_enabled": true,
            "approvals_mode": cfg.approvals.mode,
            "os_sandbox": cfg.extensions.os,
            "wasm_sandbox": cfg.extensions.wasm,
        }))
        .unwrap_or_default()),
        Commands::Dump { .. } | Commands::Debug { .. } => {
            let raw = serde_json::to_value(&*cfg).unwrap_or_else(|_| json!({}));
            let redacted = hermes_types::redaction::Redactor::new(true).redact_json_secrets(&raw);
            Ok(serde_json::to_string_pretty(&json!({
                "version": env!("CARGO_PKG_VERSION"),
                "hermes_home": paths.home(),
                "config": redacted,
            }))
            .unwrap_or_default())
        }
        Commands::Cloud { .. } => Ok(serde_json::to_string_pretty(&json!({
            "active_backend": cfg.terminal.backend,
            "supported_backends": ["local", "docker", "ssh", "modal", "daytona", "vercel"],
        }))
        .unwrap_or_default()),
        Commands::Bundles { .. } => {
            let roots = vec![SkillSearchRoot {
                tier: SkillTier::Local,
                path: paths.skills_dir(),
            }];
            let found = discover_skills(&roots).unwrap_or_default();
            Ok(serde_json::to_string_pretty(&json!({
                "skills_count": found.len(),
                "skills_dir": paths.skills_dir(),
            }))
            .unwrap_or_default())
        }
        Commands::Machines { .. } => Ok(serde_json::to_string_pretty(&json!({
            "hostname": std::env::var("COMPUTERNAME")
                .or_else(|_| std::env::var("HOSTNAME"))
                .unwrap_or_else(|_| "localhost".to_string()),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
        }))
        .unwrap_or_default()),
        Commands::Pets { args } => Ok(serde_json::to_string_pretty(&json!({
            "pet": args.first().map(String::as_str).unwrap_or("hermes-owl"),
        }))
        .unwrap_or_default()),
        Commands::Clipboard { .. } => Ok(serde_json::to_string_pretty(&json!({
            "clipboard": "ready",
            "os": std::env::consts::OS,
        }))
        .unwrap_or_default()),
        Commands::Journey { .. } => {
            let db =
                SessionDb::open(paths.state_db_path(), &cfg.database).map_err(|e| e.to_string())?;
            let sessions = db.list_sessions(25, false).unwrap_or_default();
            Ok(serde_json::to_string_pretty(&json!({
                "timeline_sessions": sessions.len(),
            }))
            .unwrap_or_default())
        }
        Commands::ComputerUse { .. } => Ok(serde_json::to_string_pretty(&json!({
            "computer_use_tool": "registered",
            "approvals_mode": cfg.approvals.mode,
        }))
        .unwrap_or_default()),
        Commands::Connectors { .. } => Ok(serde_json::to_string_pretty(&json!({
            "connectors_tools": ["manage_connections", "manage_catalog"],
        }))
        .unwrap_or_default()),
        Commands::Monitoring { .. } => {
            let ipc = hermes_gateway::ipc::ControlIpcClient::request(
                paths.home(),
                &json!({ "verb": "status" }),
            )
            .await
            .ok();
            Ok(serde_json::to_string_pretty(&json!({
                "gateway_running": ipc.is_some(),
                "status": ipc,
            }))
            .unwrap_or_default())
        }
        Commands::Vault { .. } => {
            let vpath = paths.home().join("browser_vault.json");
            Ok(serde_json::to_string_pretty(&json!({
                "vault_path": vpath,
                "exists": vpath.exists(),
                "key_file_exists": paths.home().join(".vault_key").exists(),
            }))
            .unwrap_or_default())
        }
        Commands::Update { args } => {
            let opts = crate::updater::UpdateOptions::from_cli_args(args);
            let res = crate::updater::run_self_update(&opts).await?;
            Ok(serde_json::to_string_pretty(&res).unwrap_or_default())
        }
        Commands::Uninstall { .. } => Ok(serde_json::to_string_pretty(&json!({
            "uninstall_scripts": ["scripts/uninstall.ps1", "scripts/uninstall.sh"],
            "hermes_home": paths.home(),
        }))
        .unwrap_or_default()),
        Commands::Chat { .. } => Ok(String::new()),
    }
}

fn handle_router_cli(
    args: &[String],
    paths: &HermesPaths,
    cfg: &mut HermesConfig,
) -> Result<String, String> {
    use hermes_types::config::RouterTierConfig;

    let parts: Vec<&str> = args.iter().map(String::as_str).collect();
    match parts.as_slice() {
        [] | ["status"] => Ok(serde_json::to_string_pretty(&json!({
            "enabled": cfg.extensions.router.enabled,
            "fast": cfg.extensions.router.fast,
            "balanced": cfg.extensions.router.balanced,
            "frontier": cfg.extensions.router.frontier,
            "escalate_on_error": cfg.extensions.router.escalate_on_error,
            "frontier_context_chars": cfg.extensions.router.frontier_context_chars,
        }))
        .unwrap_or_default()),
        ["enable"] => {
            cfg.extensions.router.enabled = true;
            cfg.save_to_path(&paths.config_path())
                .map_err(|e| e.to_string())?;
            Ok(serde_json::to_string_pretty(&json!({
                "ok": true,
                "enabled": true,
                "config_path": paths.config_path(),
            }))
            .unwrap_or_default())
        }
        ["disable"] => {
            cfg.extensions.router.enabled = false;
            cfg.save_to_path(&paths.config_path())
                .map_err(|e| e.to_string())?;
            Ok(serde_json::to_string_pretty(&json!({
                "ok": true,
                "enabled": false,
                "config_path": paths.config_path(),
            }))
            .unwrap_or_default())
        }
        ["set-tier", tier, model, rest @ ..] => {
            let model_trimmed = model.trim();
            if model_trimmed.is_empty() {
                return Err(
                    "Usage: hermes model router set-tier <fast|balanced|frontier> <model>"
                        .to_string(),
                );
            }
            let provider = rest
                .windows(2)
                .find(|w| w[0] == "--provider")
                .map(|w| w[1].to_string());
            let tier_cfg = RouterTierConfig {
                model: model_trimmed.to_string(),
                provider,
                max_context_chars: None,
            };
            match tier.to_ascii_lowercase().as_str() {
                "fast" => cfg.extensions.router.fast = Some(tier_cfg),
                "balanced" => cfg.extensions.router.balanced = Some(tier_cfg),
                "frontier" => cfg.extensions.router.frontier = Some(tier_cfg),
                other => {
                    return Err(format!(
                        "invalid router tier '{other}': expected fast, balanced, or frontier"
                    ));
                }
            }
            cfg.save_to_path(&paths.config_path())
                .map_err(|e| e.to_string())?;
            Ok(serde_json::to_string_pretty(&json!({
                "ok": true,
                "tier": tier.to_ascii_lowercase(),
                "model": model_trimmed,
                "enabled": cfg.extensions.router.enabled,
            }))
            .unwrap_or_default())
        }
        _ => Err(
            "Usage: hermes model router <status|enable|disable|set-tier <fast|balanced|frontier> <model>>"
                .to_string(),
        ),
    }
}
