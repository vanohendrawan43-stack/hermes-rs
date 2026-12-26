#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Wave 2A Live Runtime-Wiring Integration Tests:
//! Verifies real production entrypoints (`.env` + `build_transport`, unified `GatewayRunner` +
//! Telegram polling + `production_agent_factory` + `DashboardTelemetryHub` SSE + `ext_replay_traces`,
//! `CronRunner` -> Telegram delivery, secret redaction in `hermes auth`/`config`/Telegram errors,
//! and `DashboardApprovalQueue` -> `HermesApprovalGate` live unblocking).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use hermes_cli::agent_factory::{DashboardApprovalPrompter, production_agent_factory};
use hermes_cli::cli::Commands;
use hermes_cli::subcommands::execute_subcommand;
use hermes_cli::{build_transport, lookup_env_key, merged_env_map};
use hermes_dashboard::DashboardState;
use hermes_gateway::adapter::PlatformAdapter;
use hermes_gateway::cron::runner::CronRunner;
use hermes_gateway::cron::store::FileCronStore;
use hermes_gateway::daemon::GatewayRunner;
use hermes_gateway::platforms::api_server::{ApiServerConfig, ApiServerHandle};
use hermes_gateway::platforms::telegram::TelegramAdapter;
use hermes_memory::files::MemoryStore;
use hermes_memory::replay::ReplayStore;
use hermes_memory::sqlite::SessionDb;
use hermes_providers::CompletionRequest;
use hermes_tools::approval::HermesApprovalGate;
use hermes_types::config::{ApprovalsConfig, HermesConfig};
use hermes_types::paths::HermesPaths;
use hermes_types::traits::{
    ApprovalDecision, ApprovalGate, CronJobRecord, CronStore, TelemetrySink, ToolContext,
};
use hermes_types::wire::{ApiMode, Message};
use parking_lot::Mutex;
use serde_json::json;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

#[tokio::test]
async fn test_wave2a_dotenv_openai_base_url_priority_and_provider_isolation() {
    let mock_server = MockServer::start().await;
    let sse = concat!(
        "data: {\"id\":\"cmpl-9r\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"9Router OK\"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"cmpl-9r\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("authorization", "Bearer sk-9router-preferred"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse),
        )
        .mount(&mock_server)
        .await;

    let tmp = TempDir::new().unwrap();
    let paths = HermesPaths::from_home(tmp.path().to_path_buf());
    std::fs::write(
        paths.env_path(),
        format!(
            "OPENAI_BASE_URL={}/v1\nOPENAI_API_KEY=sk-9router-preferred\nOPENROUTER_API_KEY=sk-or-should-not-win\nTELEGRAM_BOT_TOKEN=123:ABC\nAPI_SERVER_KEY=dash-secret\n",
            mock_server.uri()
        ),
    )
    .unwrap();

    let env_map = merged_env_map(&paths);
    assert_eq!(
        lookup_env_key("API_SERVER_KEY", &env_map).as_deref(),
        Some("dash-secret")
    );
    assert_eq!(
        lookup_env_key("TELEGRAM_BOT_TOKEN", &env_map).as_deref(),
        Some("123:ABC")
    );

    // Even when config.yaml has `provider: anthropic`, OPENAI_BASE_URL in `.env` must select
    // ChatCompletions and prioritize OPENAI_API_KEY ahead of OPENROUTER_API_KEY!
    let mut cfg = HermesConfig::default();
    cfg.model.provider = "anthropic".to_string();
    assert_eq!(cfg.model.explicit_base_url(), None);

    let transport = build_transport(&cfg, None, None, &env_map).expect("build_transport");
    assert_eq!(transport.api_mode(), ApiMode::ChatCompletions);

    let resp = transport
        .complete(
            CompletionRequest::new("claude-sonnet-4-5", vec![Message::user("ping")]),
            CancellationToken::new(),
        )
        .await
        .expect("9router completion");
    assert_eq!(
        resp.message
            .content
            .map(|c| c.as_text())
            .unwrap_or_default(),
        "9Router OK"
    );
}

struct OnceTelegramUpdates {
    served: AtomicUsize,
}

impl Respond for OnceTelegramUpdates {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        if self.served.fetch_add(1, Ordering::SeqCst) == 0 {
            ResponseTemplate::new(200).set_body_json(json!({
                "ok": true,
                "result": [{
                    "update_id": 1001,
                    "message": {
                        "message_id": 55,
                        "chat": { "id": 777001, "type": "private" },
                        "from": { "id": 888001, "username": "alice" },
                        "text": "Hello Hermes live gateway!"
                    }
                }]
            }))
        } else {
            ResponseTemplate::new(200).set_body_json(json!({ "ok": true, "result": [] }))
        }
    }
}

#[tokio::test]
async fn test_wave2a_unified_gateway_telegram_inbound_dashboard_sse_and_replay_trace() {
    let mock = MockServer::start().await;
    let bot_token = "999888:AAH_LIVE_TEST_TOKEN";
    let sent_counter = Arc::new(AtomicUsize::new(0));
    let sent_counter_clone = Arc::clone(&sent_counter);

    Mock::given(method("GET"))
        .and(path(format!("/bot{bot_token}/getMe")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ok": true,
            "result": { "id": 999888, "is_bot": true, "username": "hermes_test_bot" }
        })))
        .mount(&mock)
        .await;

    Mock::given(method("POST"))
        .and(path(format!("/bot{bot_token}/getUpdates")))
        .respond_with(OnceTelegramUpdates {
            served: AtomicUsize::new(0),
        })
        .mount(&mock)
        .await;

    Mock::given(method("POST"))
        .and(path(format!("/bot{bot_token}/sendChatAction")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "ok": true, "result": true })),
        )
        .mount(&mock)
        .await;

    Mock::given(method("POST"))
        .and(path(format!("/bot{bot_token}/sendMessage")))
        .respond_with(move |_req: &Request| {
            sent_counter_clone.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_json(json!({
                "ok": true,
                "result": { "message_id": 9001 }
            }))
        })
        .mount(&mock)
        .await;

    let llm_sse = concat!(
        "data: {\"id\":\"cmpl-tg-1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Unified Gateway Reply!\"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"cmpl-tg-1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}\n\n",
        "data: [DONE]\n\n"
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(llm_sse),
        )
        .mount(&mock)
        .await;

    let tmp = TempDir::new().unwrap();
    let paths = HermesPaths::from_home(tmp.path().to_path_buf());
    std::fs::write(
        paths.env_path(),
        format!(
            "OPENAI_BASE_URL={}/v1\nOPENAI_API_KEY=sk-test-unified\nGATEWAY_ALLOW_ALL_USERS=true\n",
            mock.uri()
        ),
    )
    .unwrap();
    let cfg = HermesConfig::default();
    cfg.save_to_path(&paths.config_path()).unwrap();

    let db = Arc::new(SessionDb::open(paths.state_db_path(), &cfg.database).unwrap());
    let mem = MemoryStore::with_defaults(paths.memories_dir());
    let cron_store: Arc<dyn CronStore> = Arc::new(FileCronStore::new(paths.cron_dir()));
    let dash_state = Arc::new(DashboardState::new(
        Arc::clone(&db),
        cfg.extensions.budget.clone(),
        Arc::new(Mutex::new(mem)),
        paths.skills_dir(),
        Some(cron_store),
    ));
    let telemetry_sink: Arc<dyn TelemetrySink> =
        Arc::clone(&dash_state.telemetry) as Arc<dyn TelemetrySink>;
    let approval_queue = Arc::clone(&dash_state.approvals);

    let factory = production_agent_factory(
        paths.clone(),
        "gateway",
        Some(Arc::clone(&telemetry_sink)),
        Some(approval_queue),
    );
    let env_map = merged_env_map(&paths);

    let runner = Arc::new(GatewayRunner::new(paths.home(), "default"));
    runner.configure_inbound(factory.clone(), Some(telemetry_sink), &env_map);

    let tg: Arc<dyn PlatformAdapter> = Arc::new(TelegramAdapter::new(bot_token, Some(mock.uri())));
    runner.register_adapter("default", Arc::clone(&tg));

    let cron = Arc::new(CronRunner::new(paths.cron_dir(), factory.clone()).unwrap());
    cron.register_adapter(Arc::clone(&tg));

    let _ipc = runner.start().await.expect("start gateway");
    let api_srv = ApiServerHandle::start(
        "127.0.0.1:0",
        ApiServerConfig {
            dashboard: Some(Arc::clone(&dash_state)),
            gateway: Some(Arc::clone(&runner)),
            ..Default::default()
        },
        factory,
    )
    .await
    .expect("start api+dashboard");

    // Wait up to 5s for Telegram inbound poll -> AIAgent -> Telegram sendMessage
    for _ in 0..50 {
        if sent_counter.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        sent_counter.load(Ordering::SeqCst) >= 1,
        "expected Telegram sendMessage to be called from live inbound loop"
    );

    // Verify live telemetry events were emitted to the shared DashboardTelemetryHub
    let events = dash_state.telemetry.recent_events();
    assert!(
        events.iter().any(|e| e.label.contains("inbound telegram")),
        "expected inbound telegram telemetry event, got: {events:?}"
    );
    assert!(
        events.iter().any(|e| e.label.contains("outbound telegram")),
        "expected outbound telegram telemetry event, got: {events:?}"
    );

    // Verify replay trace was automatically recorded in `ext_replay_traces`
    let replay_store = ReplayStore::new(Arc::clone(&db)).unwrap();
    let sessions = db.list_sessions(20, false).unwrap();
    let has_trace = sessions.iter().any(|s| {
        replay_store
            .list_traces(&s.id)
            .map(|t| !t.is_empty())
            .unwrap_or(false)
    });
    assert!(
        has_trace,
        "expected automatic replay trace in ext_replay_traces"
    );

    // Verify CronRunner delivers to the registered Telegram adapter (no "adapter not registered"!)
    let before_cron = sent_counter.load(Ordering::SeqCst);
    let cron_job = CronJobRecord {
        id: "cron-tg-1".to_string(),
        name: Some("Telegram Digest".to_string()),
        schedule: "every 1h".to_string(),
        prompt: "Send digest".to_string(),
        enabled: true,
        timezone: None,
        deliver: Some(json!("telegram:777001")),
        next_run_at: None,
        extra: BTreeMap::new(),
    };
    let cron_res = cron
        .execute_job(&cron_job, "manual", None)
        .await
        .expect("cron execute");
    assert_eq!(
        cron_res.status, "completed",
        "cron output: {}",
        cron_res.output
    );
    assert!(
        sent_counter.load(Ordering::SeqCst) > before_cron,
        "expected CronRunner to deliver output to registered TelegramAdapter"
    );

    api_srv.shutdown();
    runner.shutdown().await;
}

#[tokio::test]
async fn test_wave2a_secret_redaction_in_auth_config_and_telegram_errors() {
    let tmp = TempDir::new().unwrap();
    let paths = HermesPaths::from_home(tmp.path().to_path_buf());
    let mut cfg = HermesConfig::default();
    cfg.model.api_key = Some("sk-ant-api03-SUPERSECRETKEY1234567890".to_string());
    cfg.model.default_headers.insert(
        "Authorization".to_string(),
        "Bearer tok-secret-header-9999999".to_string(),
    );

    // 1. `hermes config` must redact plaintext secrets
    let cfg_out = execute_subcommand(&Commands::Config { args: Vec::new() }, &paths, &mut cfg)
        .await
        .unwrap();
    assert!(!cfg_out.contains("SUPERSECRETKEY1234567890"));
    assert!(!cfg_out.contains("tok-secret-header-9999999"));

    // 2. `hermes auth add` + `hermes auth status` must redact raw tokens
    let _ = execute_subcommand(
        &Commands::Auth {
            args: vec![
                "add".to_string(),
                "openai".to_string(),
                "sk-proj-RAW_SECRET_TOKEN_XYZ987654".to_string(),
            ],
        },
        &paths,
        &mut cfg,
    )
    .await
    .unwrap();
    let auth_out = execute_subcommand(
        &Commands::Auth {
            args: vec!["status".to_string()],
        },
        &paths,
        &mut cfg,
    )
    .await
    .unwrap();
    assert!(!auth_out.contains("RAW_SECRET_TOKEN_XYZ987654"));

    // 3. Telegram network error must NOT leak `/bot<TOKEN>/`
    let secret_tok = "123456789:AAH_SUPER_SECRET_BOT_TOKEN_999";
    let bad_tg = TelegramAdapter::new(secret_tok, Some("http://127.0.0.1:1".to_string()));
    let err = bad_tg.connect().await.expect_err("unreachable port");
    assert!(
        !err.contains("AAH_SUPER_SECRET_BOT_TOKEN_999"),
        "telegram error leaked bot token: {err}"
    );
}

#[tokio::test]
async fn test_wave2a_dashboard_approval_queue_unblocks_approval_gate() {
    let tmp = TempDir::new().unwrap();
    let db = Arc::new(SessionDb::open(tmp.path().join("state.db"), &Default::default()).unwrap());
    let mem = MemoryStore::with_defaults(tmp.path().join("memories"));
    let dash = Arc::new(DashboardState::new(
        db,
        Default::default(),
        Arc::new(Mutex::new(mem)),
        tmp.path().join("skills"),
        None,
    ));

    let prompter = Arc::new(DashboardApprovalPrompter::new(
        Arc::clone(&dash.approvals),
        "sess-apr-1",
        Duration::from_secs(5),
    ));
    let gate = Arc::new(HermesApprovalGate::from_config(
        &ApprovalsConfig {
            mode: Some("manual".to_string()),
            ..Default::default()
        },
        None,
        Some(prompter),
    ));

    let gate_clone = Arc::clone(&gate);
    let check_task = tokio::spawn(async move {
        let ctx = ToolContext {
            session_id: "sess-apr-1".to_string(),
            task_id: "t-apr".to_string(),
            platform: "gateway".to_string(),
            cwd: PathBuf::from("."),
            cancel_token: CancellationToken::new(),
            is_subagent: false,
            is_background_review: false,
        };
        gate_clone
            .check_command("rm -rf ./temp_build_dir", &ctx)
            .await
    });

    // Wait for pending approval to appear in DashboardApprovalQueue, then resolve with "allow"
    let req_id = loop {
        let pending = dash.approvals.list_pending();
        if let Some(first) = pending.first() {
            break first.request_id.clone();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let resolved = dash.approvals.resolve(&req_id, "allow").expect("resolve");
    assert_eq!(resolved.status, "allow");

    let decision = check_task.await.unwrap().expect("gate decision");
    assert_eq!(decision, ApprovalDecision::Allow);
}
