#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Wave 3 Production Hardening & Real-World Bugfix Regression Tests:
//! 1. RAII `TurnLeaseGuard` releases `session_turn_leases` on future drop/cancel &
//!    `cleanup_stale_turn_leases` purges dead-PID leases.
//! 2. Idempotent `create_session`, automatic history hydration on gateway session reopen,
//!    and `repair_message_sequence` stripping orphaned `tool_calls`.
//! 3. `ChatCompletionsTransport` resilient SSE/JSON handling + reasoning-only empty-content
//!    guard + Telegram non-empty send guard.
//! 4. `hermes model set <name>` & `hermes model <name>` footgun fix.
//! 5. Dashboard `SOUL.md` (`GET/PUT /api/dashboard/memory` `target: "soul"`) + live
//!    `GatewayRunner` session cache hot-reload on Dashboard memory/skills save.
//! 6. Gateway `/stop` (immediate interrupt without blocking on `session_lock`), `/new`,
//!    typing keepalive, and `notify_pending_approval` chat alert.
//! 7. `BrowserCdpConfig::discover_ws_url` auto-discovering `webSocketDebuggerUrl` from
//!    HTTP `GET /json/version`.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures::stream;
use hermes_cli::agent_factory::production_agent_factory;
use hermes_cli::cli::Commands;
use hermes_cli::subcommands::execute_subcommand;
use hermes_core::agent::{AIAgent, AgentConfig};
use hermes_dashboard::DashboardState;
use hermes_gateway::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use hermes_gateway::daemon::GatewayRunner;
use hermes_gateway::platforms::api_server::{ApiServerConfig, ApiServerHandle};
use hermes_gateway::platforms::telegram::TelegramAdapter;
use hermes_gateway::session::{Platform, SessionSource};
use hermes_memory::files::MemoryStore;
use hermes_memory::sqlite::SessionDb;
use hermes_providers::chat_completions::{ChatCompletionsConfig, ChatCompletionsTransport};
use hermes_providers::{
    CompletionRequest, ProviderResult, ProviderTransport, TransportStream, collect_stream,
};
use hermes_tools::builtin::browser::BrowserCdpConfig;
use hermes_types::config::HermesConfig;
use hermes_types::paths::HermesPaths;
use hermes_types::wire::{
    ApiMode, FinishReason, Message, StreamEvent, TokenUsage, ToolCall, ToolCallFunction,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct SlowProvider {
    delay: Duration,
}

#[async_trait]
impl ProviderTransport for SlowProvider {
    fn api_mode(&self) -> ApiMode {
        ApiMode::ChatCompletions
    }

    async fn stream(
        &self,
        _req: CompletionRequest,
        cancel: CancellationToken,
    ) -> ProviderResult<TransportStream> {
        tokio::select! {
            _ = cancel.cancelled() => return Err(hermes_providers::ProviderError::Cancelled),
            _ = tokio::time::sleep(self.delay) => {}
        }
        Ok(Box::pin(stream::iter(vec![
            Ok(StreamEvent::TextDelta {
                text: "slow-done".to_string(),
            }),
            Ok(StreamEvent::Done {
                finish_reason: FinishReason::Stop,
                usage: Some(TokenUsage::default()),
            }),
        ])))
    }
}

struct ReasoningOnlyProvider;

#[async_trait]
impl ProviderTransport for ReasoningOnlyProvider {
    fn api_mode(&self) -> ApiMode {
        ApiMode::ChatCompletions
    }

    async fn stream(
        &self,
        _req: CompletionRequest,
        _cancel: CancellationToken,
    ) -> ProviderResult<TransportStream> {
        Ok(Box::pin(stream::iter(vec![
            Ok(StreamEvent::ReasoningDelta {
                text: "deep internal chain of thought...".to_string(),
            }),
            Ok(StreamEvent::Done {
                finish_reason: FinishReason::Stop,
                usage: Some(TokenUsage {
                    input_tokens: 10,
                    output_tokens: 20,
                    reasoning_tokens: 20,
                    ..Default::default()
                }),
            }),
        ])))
    }
}

#[tokio::test]
async fn test_wave3_turn_lease_guard_releases_on_drop_and_cleans_dead_pid() {
    let tmp = TempDir::new().unwrap();
    let cfg = HermesConfig::default();
    let db = Arc::new(SessionDb::open(tmp.path().join("state.db"), &cfg.database).unwrap());

    // 1. Insert a stale lease held by a dead PID (`hermes-rs-999999`).
    assert!(
        db.acquire_turn_lease("sess_dead", "hermes-rs-999999", Duration::from_secs(300))
            .unwrap()
    );
    let cleaned = db.cleanup_stale_turn_leases().unwrap();
    assert_eq!(cleaned, 1);
    assert!(
        db.acquire_turn_lease("sess_dead", "hermes-rs-new", Duration::from_secs(60))
            .unwrap()
    );
    db.release_turn_lease("sess_dead", "hermes-rs-new").unwrap();

    // 2. Drop `run_conversation` mid-flight via timeout: RAII `TurnLeaseGuard` must release lease immediately!
    db.create_session("sess_drop", "cli", None, None, None, Some("m"), None, None)
        .unwrap();
    let mut agent = AIAgent::new(
        AgentConfig {
            model: "test-model".to_string(),
            ..Default::default()
        },
        Arc::new(SlowProvider {
            delay: Duration::from_secs(10),
        }),
        None,
    )
    .with_session_db(Arc::clone(&db))
    .with_session_id("sess_drop");

    let timed = tokio::time::timeout(
        Duration::from_millis(80),
        agent.run_conversation("hello slow"),
    )
    .await;
    assert!(timed.is_err(), "future should have been dropped on timeout");

    // Lease MUST be free immediately (not stuck for 300s!).
    assert!(
        db.acquire_turn_lease("sess_drop", "other-holder", Duration::from_secs(60))
            .unwrap(),
        "RAII TurnLeaseGuard must release session_turn_leases when future is dropped"
    );
}

#[tokio::test]
async fn test_wave3_session_reopen_idempotent_hydrates_history_and_repairs_orphaned_tool_calls() {
    let tmp = TempDir::new().unwrap();
    let paths = HermesPaths::from_home(tmp.path().to_path_buf());
    let mut cfg = HermesConfig::default();
    cfg.model.base_url = "http://127.0.0.1:1/v1".to_string();
    cfg.save_to_path(&paths.config_path()).unwrap();

    let db = SessionDb::open(paths.state_db_path(), &cfg.database).unwrap();
    let sid = "agent:default:telegram:dm:12345";
    db.create_session(sid, "gateway", None, None, None, Some("m1"), None, None)
        .unwrap();
    // Calling create_session a second time must be idempotent (no UNIQUE constraint error).
    db.create_session(sid, "gateway", None, None, None, Some("m1"), None, None)
        .unwrap();

    db.append_message(sid, &Message::user("first question"))
        .unwrap();
    db.append_message(sid, &Message::assistant("first answer"))
        .unwrap();
    // Simulate a crash mid-tool-call: assistant message with tool_calls and NO tool result!
    let mut orphan = Message::assistant("");
    orphan.tool_calls = Some(vec![ToolCall {
        id: "call_orphan_1".to_string(),
        call_type: "function".to_string(),
        function: ToolCallFunction {
            name: "read_file".to_string(),
            arguments: r#"{"path":"foo"}"#.to_string(),
        },
        thought_signature: None,
        extra: BTreeMap::new(),
    }]);
    db.append_message(sid, &orphan).unwrap();

    let factory = production_agent_factory(paths, "gateway", None, None);
    let reopened = factory(sid, None).unwrap();
    assert!(
        reopened.messages.len() >= 2,
        "expected prior conversation history to be hydrated on restart"
    );
    // Orphaned tool_call without matching tool result must have been pruned/repaired!
    assert!(
        !reopened.messages.iter().any(|m| m.tool_calls.is_some()),
        "orphaned tool_calls must be repaired before next LLM call"
    );
}

#[tokio::test]
async fn test_wave3_reasoning_only_empty_content_guard_and_sse_json_resilience() {
    // 1. Reasoning-only provider must never return empty `final_text`.
    let mut agent = AIAgent::new(
        AgentConfig {
            model: "deepseek-r1".to_string(),
            ..Default::default()
        },
        Arc::new(ReasoningOnlyProvider),
        None,
    );
    let outcome = agent.run_conversation("think hard").await.unwrap();
    assert!(
        !outcome.final_text.trim().is_empty(),
        "reasoning-only completion must emit a non-empty fallback reply"
    );

    // 2. ChatCompletionsTransport handles SSE even when non-streaming was requested, and JSON when streaming was requested.
    let server = MockServer::start().await;
    let sse_body = "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"from-sse\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    Mock::given(method("POST"))
        .and(path("/sse/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/json/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "c2",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "from-json" },
                "finish_reason": "stop"
            }]
        })))
        .mount(&server)
        .await;

    let t_sse = ChatCompletionsTransport::new(ChatCompletionsConfig::new(
        format!("{}/sse", server.uri()),
        Some("k".to_string()),
    ))
    .unwrap();
    let mut req_nonstream = CompletionRequest::new("m", vec![Message::user("hi")]);
    req_nonstream.stream = false;
    let st1 = t_sse
        .stream(req_nonstream, CancellationToken::new())
        .await
        .unwrap();
    let resp1 = collect_stream(st1).await.unwrap();
    assert_eq!(
        resp1.message.content.as_ref().unwrap().as_text(),
        "from-sse"
    );

    let t_json = ChatCompletionsTransport::new(ChatCompletionsConfig::new(
        format!("{}/json", server.uri()),
        Some("k".to_string()),
    ))
    .unwrap();
    let mut req_stream = CompletionRequest::new("m", vec![Message::user("hi")]);
    req_stream.stream = true;
    let st2 = t_json
        .stream(req_stream, CancellationToken::new())
        .await
        .unwrap();
    let resp2 = collect_stream(st2).await.unwrap();
    assert_eq!(
        resp2.message.content.as_ref().unwrap().as_text(),
        "from-json"
    );

    // 3. TelegramAdapter never sends empty text to sendMessage.
    Mock::given(method("POST"))
        .and(path("/botTESTTOK/sendMessage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ok": true,
            "result": { "message_id": 77 }
        })))
        .mount(&server)
        .await;
    let tg = TelegramAdapter::new("TESTTOK", Some(server.uri()));
    let res = tg.send("123", "   ", None).await.unwrap();
    assert!(res.success);
    let reqs = server.received_requests().await.unwrap();
    let tg_req = reqs
        .iter()
        .find(|r| r.url.path() == "/botTESTTOK/sendMessage")
        .unwrap();
    let tg_body: Value = serde_json::from_slice(&tg_req.body).unwrap();
    assert!(
        !tg_body["text"].as_str().unwrap_or("").trim().is_empty(),
        "Telegram sendMessage payload must never contain empty text"
    );
}

#[tokio::test]
async fn test_wave3_hermes_model_set_and_positional_footgun_fix() {
    let tmp = TempDir::new().unwrap();
    let paths = HermesPaths::from_home(tmp.path().to_path_buf());
    let mut cfg = HermesConfig::default();

    // `hermes model set my-combo` must set "my-combo", NOT "set"!
    let out1 = execute_subcommand(
        &Commands::Model {
            args: vec!["set".to_string(), "my-combo".to_string()],
        },
        &paths,
        &mut cfg,
    )
    .await
    .unwrap();
    assert!(out1.contains("my-combo"));
    assert_eq!(cfg.model.default, "my-combo");

    // `hermes model other-combo` still works.
    let _ = execute_subcommand(
        &Commands::Model {
            args: vec!["other-combo".to_string()],
        },
        &paths,
        &mut cfg,
    )
    .await
    .unwrap();
    assert_eq!(cfg.model.default, "other-combo");

    // Bare `hermes model set` returns an error instead of saving "set".
    let err = execute_subcommand(
        &Commands::Model {
            args: vec!["set".to_string()],
        },
        &paths,
        &mut cfg,
    )
    .await;
    assert!(err.is_err());
    assert_eq!(cfg.model.default, "other-combo");
}

#[tokio::test]
async fn test_wave3_dashboard_soul_md_editor_and_gateway_session_hot_reload() {
    let tmp = TempDir::new().unwrap();
    let paths = HermesPaths::from_home(tmp.path().to_path_buf());
    let cfg = HermesConfig::default();
    let db = Arc::new(SessionDb::open(paths.state_db_path(), &cfg.database).unwrap());
    let mem = Arc::new(Mutex::new(MemoryStore::with_defaults(paths.memories_dir())));
    let dash = Arc::new(
        DashboardState::new(
            Arc::clone(&db),
            cfg.extensions.budget.clone(),
            mem,
            paths.skills_dir(),
            None,
        )
        .with_soul_path(paths.soul_md_path()),
    );
    let runner = Arc::new(GatewayRunner::new(paths.home(), "default"));
    // Seed a cached session in GatewayRunner::inbound.sessions so we can verify hot-reload clears it.
    let dummy_agent = AIAgent::new(
        AgentConfig::default(),
        Arc::new(ReasoningOnlyProvider),
        None,
    );
    runner.inbound.sessions.lock().await.insert(
        "agent:default:telegram:dm:1".to_string(),
        Arc::new(tokio::sync::Mutex::new(dummy_agent)),
    );
    assert_eq!(runner.inbound.sessions.lock().await.len(), 1);

    let factory: hermes_gateway::GatewayAgentFactory = Arc::new(|_, _| Err("not used".to_string()));
    let srv = ApiServerHandle::start(
        "127.0.0.1:0",
        ApiServerConfig {
            dashboard: Some(dash),
            gateway: Some(Arc::clone(&runner)),
            ..Default::default()
        },
        factory,
    )
    .await
    .unwrap();

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let put_resp = client
        .put(format!("http://{}/api/dashboard/memory", srv.addr))
        .json(&json!({
            "target": "soul",
            "content": "You are Hermes, a concise Rust systems assistant."
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(put_resp.status().as_u16(), 200);

    let get_resp: Value = client
        .get(format!("http://{}/api/dashboard/memory", srv.addr))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        get_resp["soul_content"],
        "You are Hermes, a concise Rust systems assistant."
    );
    assert_eq!(
        runner.inbound.sessions.lock().await.len(),
        0,
        "PUT /api/dashboard/memory must hot-reload (invalidate) cached gateway sessions"
    );

    srv.shutdown();
}

struct RecordingAdapter {
    sent_messages: Mutex<Vec<String>>,
    typing_count: AtomicUsize,
}

#[async_trait]
impl PlatformAdapter for RecordingAdapter {
    fn platform(&self) -> Platform {
        Platform::Telegram
    }

    async fn connect(&self) -> Result<(), String> {
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), String> {
        Ok(())
    }

    async fn send(
        &self,
        _chat_id: &str,
        content: &str,
        _metadata: Option<&Value>,
    ) -> Result<SendResult, String> {
        self.sent_messages.lock().push(content.to_string());
        Ok(SendResult::ok("m1"))
    }

    async fn send_typing(&self, _chat_id: &str) -> Result<(), String> {
        self.typing_count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn test_wave3_gateway_stop_new_typing_and_approval_notification() {
    let tmp = TempDir::new().unwrap();
    let runner = Arc::new(GatewayRunner::new(tmp.path(), "default"));
    let mut env = BTreeMap::new();
    env.insert("GATEWAY_ALLOW_ALL_USERS".to_string(), "true".to_string());

    let factory: hermes_gateway::GatewayAgentFactory = Arc::new(|sid, _| {
        Ok(AIAgent::new(
            AgentConfig {
                model: "slow".to_string(),
                ..Default::default()
            },
            Arc::new(SlowProvider {
                delay: Duration::from_secs(5),
            }),
            None,
        )
        .with_session_id(sid.to_string()))
    });
    runner.configure_inbound(factory, None, &env);

    let adapter = Arc::new(RecordingAdapter {
        sent_messages: Mutex::new(Vec::new()),
        typing_count: AtomicUsize::new(0),
    });

    let make_event = |id: &str, text: &str| {
        let mut src = SessionSource::new(Platform::Telegram, "chat_99");
        src.user_id = Some("u99".to_string());
        MessageEvent {
            message_id: id.to_string(),
            text: text.to_string(),
            message_type: MessageType::Text,
            source: src,
            metadata: HashMap::new(),
            attachments: Vec::new(),
        }
    };

    // Start slow turn in background.
    let inb = Arc::clone(&runner.inbound);
    let adp = Arc::clone(&adapter) as Arc<dyn PlatformAdapter>;
    let slow_task = tokio::spawn(async move {
        inb.dispatch_event("default", adp, make_event("m_slow", "take your time"))
            .await;
    });
    tokio::time::sleep(Duration::from_millis(120)).await;

    // Verify typing was sent and test approval notification to chat.
    assert!(adapter.typing_count.load(Ordering::SeqCst) >= 1);
    let skey = hermes_gateway::session::build_session_key(
        &make_event("x", "x").source,
        false,
        false,
        Some("default"),
    );
    runner
        .inbound
        .notify_pending_approval(&skey, "terminal", "rm -rf /tmp/demo");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        adapter
            .sent_messages
            .lock()
            .iter()
            .any(|m| m.contains("Menunggu persetujuan")),
        "expected pending approval notice to be sent to chat"
    );

    // Send `/stop` while slow turn is still in-flight -> must interrupt immediately!
    runner
        .inbound
        .dispatch_event(
            "default",
            Arc::clone(&adapter) as Arc<dyn PlatformAdapter>,
            make_event("m_stop", "/stop"),
        )
        .await;
    let _ = tokio::time::timeout(Duration::from_secs(2), slow_task)
        .await
        .expect("/stop must unblock slow turn well before 5s delay");

    // Send `/new` -> clears session and confirms.
    runner
        .inbound
        .dispatch_event(
            "default",
            Arc::clone(&adapter) as Arc<dyn PlatformAdapter>,
            make_event("m_new", "/new"),
        )
        .await;
    assert!(
        adapter
            .sent_messages
            .lock()
            .iter()
            .any(|m| m.contains("fresh conversation")),
        "expected /new confirmation message"
    );
}

#[tokio::test]
async fn test_wave3_browser_cdp_auto_discovery_from_http_json_version() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/json/version"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "Browser": "Chrome/132.0.0.0",
            "webSocketDebuggerUrl": "ws://127.0.0.1:9222/devtools/browser/wave3-uuid-123"
        })))
        .mount(&server)
        .await;

    let cdp = BrowserCdpConfig::new(Some(server.uri()));
    let discovered = cdp.discover_ws_url(&server.uri()).await.unwrap();
    assert_eq!(
        discovered,
        "ws://127.0.0.1:9222/devtools/browser/wave3-uuid-123"
    );

    // Direct ws:// URL passes through untouched.
    let direct = cdp
        .discover_ws_url("ws://127.0.0.1:9222/devtools/browser/direct")
        .await
        .unwrap();
    assert_eq!(direct, "ws://127.0.0.1:9222/devtools/browser/direct");
}

#[test]
fn test_wave3_process_sandbox_guard_disarm_and_parent_pid_safety() {
    // Disarmed guard never terminates on drop; `is_pid_alive` reports current process alive
    // and nonexistent PID dead.
    let me = std::process::id();
    assert!(hermes_os::is_pid_alive(me));
    assert!(!hermes_os::is_pid_alive(999_999));

    let limits = hermes_os::SandboxLimits {
        kill_on_close: false,
        max_memory_mb: None,
        max_active_processes: None,
    };
    if let Ok(mut guard) = hermes_os::ProcessSandboxGuard::attach_pid(me, &limits) {
        guard.disarm();
        drop(guard);
    }
    assert!(hermes_os::is_pid_alive(me));
}
