#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use futures::{SinkExt, StreamExt, stream};
use hermes_cli::acp::AgentFactory;
use hermes_cli::session_rules_imports::validate_import_payload;
use hermes_cli::skins::{BUILTIN_SKIN_NAMES, TerminalPolarity};
use hermes_cli::slash::SlashSessionState;
use hermes_cli::tui::render::render_tui;
use hermes_cli::tui::{
    ActiveModal, ComposerState, SubagentDockEntry, ToolActivityEntry, TuiAction, TuiApp,
};
use hermes_cli::tui_gateway::TuiGatewayServer;
use hermes_core::agent::{AIAgent, AgentConfig};
use hermes_providers::{CompletionRequest, ProviderResult, ProviderTransport, TransportStream};
use hermes_tools::builtin::desktop::DesktopUiBridge;
use hermes_types::traits::ToolContext;
use hermes_types::wire::{ApiMode, FinishReason, StreamEvent};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct MockLiveProvider;

#[async_trait]
impl ProviderTransport for MockLiveProvider {
    fn api_mode(&self) -> ApiMode {
        ApiMode::ChatCompletions
    }

    async fn stream(
        &self,
        request: CompletionRequest,
        _cancel: CancellationToken,
    ) -> ProviderResult<TransportStream> {
        let last_user = request
            .messages
            .iter()
            .rev()
            .find(|m| matches!(m.role, hermes_types::wire::Role::User))
            .and_then(|m| m.content.as_ref())
            .map(|c| c.as_text())
            .unwrap_or_default();
        let reply = format!("AIAgent live reply -> {last_user}");
        let events: Vec<ProviderResult<StreamEvent>> = vec![
            Ok(StreamEvent::TextDelta { text: reply }),
            Ok(StreamEvent::Done {
                finish_reason: FinishReason::Stop,
                usage: None,
            }),
        ];
        Ok(Box::pin(stream::iter(events)))
    }
}

fn mock_agent_factory() -> AgentFactory {
    Arc::new(|session_id: &str, model_override: Option<&str>| {
        let mut cfg = AgentConfig::default();
        if let Some(m) = model_override {
            cfg.model = m.to_string();
        }
        cfg.platform = "tui_gateway".to_string();
        Ok(AIAgent::new(
            cfg,
            Arc::new(MockLiveProvider) as Arc<dyn ProviderTransport>,
            None,
        )
        .with_session_id(session_id))
    })
}

fn sample_slash_state() -> SlashSessionState {
    SlashSessionState {
        session_id: "tui-sess-1".to_string(),
        model: "anthropic/claude-opus-4.6".to_string(),
        reasoning: Some("high".to_string()),
        skin: "default".to_string(),
        yolo: false,
        statusbar: true,
        timestamps: false,
        verbose_level: "new".to_string(),
        paused: false,
        muted: false,
        message_count: 0,
        active_tools: vec!["read_file".to_string(), "terminal".to_string()],
        queued_prompts: Vec::new(),
        steered_prompts: Vec::new(),
    }
}

fn buffer_to_string(terminal: &Terminal<TestBackend>) -> String {
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

#[test]
fn test_tui_headless_all_9_skins_composer_think_stream_autocomplete_and_modals() {
    let backend = TestBackend::new(100, 32);
    let mut terminal = Terminal::new(backend).unwrap();

    let mut app = TuiApp::new(
        Some("default"),
        TerminalPolarity::Dark,
        sample_slash_state(),
    );

    // 1. Render across all 9 built-in skins.
    for skin in BUILTIN_SKIN_NAMES {
        app.set_skin(skin);
        terminal.draw(|f| render_tui(f, &app)).unwrap();
        let screen = buffer_to_string(&terminal);
        assert!(
            screen.contains(skin),
            "header should display active skin '{skin}'"
        );
    }

    // 2. Multiline composer (Shift+Enter newline) + shell escape parsing.
    assert_eq!(
        ComposerState::parse_shell_escape("!git status"),
        Some("git status".to_string())
    );
    assert_eq!(
        ComposerState::parse_shell_escape("{!cargo test}"),
        Some("cargo test".to_string())
    );

    app.handle_key_event(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
    app.handle_key_event(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
    app.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
    app.handle_key_event(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
    assert_eq!(app.composer.buffer, "hi\n2");
    let action = app.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(action, TuiAction::SubmitPrompt("hi\n2".to_string()));

    // 3. Streaming `<think>` preview + tool activity lane + subagent dock.
    app.push_stream_chunk("<think>checking files</think>Here is the answer.");
    app.tool_lane.push(ToolActivityEntry {
        tool_name: "read_file".to_string(),
        status: "running".to_string(),
        detail: "Cargo.toml".to_string(),
    });
    app.subagent_dock.push(SubagentDockEntry {
        task_id: "sub-1".to_string(),
        goal: "audit deps".to_string(),
        status: "working".to_string(),
    });
    terminal.draw(|f| render_tui(f, &app)).unwrap();
    let screen = buffer_to_string(&terminal);
    assert!(screen.contains("checking files"));
    assert!(screen.contains("Here is the answer."));
    assert!(screen.contains("read_file"));
    assert!(screen.contains("audit deps"));
    app.commit_stream();

    // 4. Slash autocomplete popup + Tab completion.
    app.composer.buffer = "/mo".to_string();
    terminal.draw(|f| render_tui(f, &app)).unwrap();
    let ac_screen = buffer_to_string(&terminal);
    assert!(ac_screen.contains("Slash Commands"));
    assert!(ac_screen.contains("/model"));
    app.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert!(app.composer.buffer.starts_with('/'));

    // 5. Approval & Clarify modals.
    app.modal = Some(ActiveModal::Approval {
        command: "rm -rf build/".to_string(),
        reason: "destructive delete".to_string(),
        selected: 0,
    });
    terminal.draw(|f| render_tui(f, &app)).unwrap();
    let modal_screen = buffer_to_string(&terminal);
    assert!(modal_screen.contains("Approval Required"));
    assert!(modal_screen.contains("rm -rf build/"));
    app.handle_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    let dec = app.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        dec,
        TuiAction::ModalDecision {
            modal: "approval".to_string(),
            choice: "allow_session".to_string(),
        }
    );

    app.modal = Some(ActiveModal::Clarify {
        question: "Choose backend?".to_string(),
        choices: vec!["Local".to_string(), "Docker".to_string()],
        selected: 0,
    });
    terminal.draw(|f| render_tui(f, &app)).unwrap();
    assert!(buffer_to_string(&terminal).contains("Choose backend?"));
    let dec2 = app.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        dec2,
        TuiAction::ModalDecision {
            modal: "clarify".to_string(),
            choice: "Local".to_string(),
        }
    );
}

#[tokio::test]
async fn test_tui_gateway_ws_auth_rpc_and_desktop_ui_bridge() {
    let gw =
        TuiGatewayServer::start_with_factory("127.0.0.1:0", "secret-gw-tok", mock_agent_factory())
            .await
            .unwrap();

    // 1. Unauthorized connection must be rejected (HTTP 401).
    let unauth = connect_async(gw.ws_url()).await;
    assert!(
        unauth.is_err(),
        "unauthenticated WS client must be rejected"
    );

    // 2. Authorized connection receives `gateway.ready`.
    let auth_url = format!("{}?token=secret-gw-tok", gw.ws_url());
    let (mut ws, _) = connect_async(&auth_url).await.unwrap();
    let first = ws.next().await.unwrap().unwrap();
    let ready: Value = serde_json::from_str(first.to_text().unwrap()).unwrap();
    assert_eq!(ready["method"], "gateway.ready");

    // 3. RPC lifecycle: session.create -> session.prompt (real AIAgent) -> session.steer -> session.cancel.
    ws.send(WsMessage::Text(
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "session.create",
            "params": { "session_id": "s-ws-1", "model": "gpt-4o" }
        })
        .to_string()
        .into(),
    ))
    .await
    .unwrap();

    let mut got_create_resp = false;
    for _ in 0..4 {
        let msg = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let v: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
        if v.get("id") == Some(&json!(1)) {
            assert_eq!(v["result"]["session_id"], "s-ws-1");
            got_create_resp = true;
            break;
        }
    }
    assert!(got_create_resp);

    // Execute real `AIAgent::run_conversation` via `session.prompt`.
    ws.send(WsMessage::Text(
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session.prompt",
            "params": { "session_id": "s-ws-1", "prompt": "check live agent" }
        })
        .to_string()
        .into(),
    ))
    .await
    .unwrap();

    let mut got_prompt_resp = false;
    for _ in 0..6 {
        let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let v: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
        if v.get("id") == Some(&json!(2)) {
            let text = v["result"]["text"].as_str().unwrap_or("");
            assert!(
                text.contains("AIAgent live reply -> check live agent"),
                "expected real AIAgent response, got: {text}"
            );
            assert!(!text.starts_with("ack:"), "must not return dummy ack");
            assert_eq!(v["result"]["api_calls"], 1);
            got_prompt_resp = true;
            break;
        }
    }
    assert!(got_prompt_resp);

    // Exercise `session.steer` and `session.cancel` wired to InterruptController.
    ws.send(WsMessage::Text(
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session.steer",
            "params": { "session_id": "s-ws-1", "message": "focus on tests" }
        })
        .to_string()
        .into(),
    ))
    .await
    .unwrap();
    let mut got_steer = false;
    for _ in 0..5 {
        let msg = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let v: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
        if v.get("id") == Some(&json!(3)) {
            assert!(v["result"]["steer_id"].as_str().is_some());
            got_steer = true;
            break;
        }
    }
    assert!(got_steer);

    ws.send(WsMessage::Text(
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "session.cancel",
            "params": { "session_id": "s-ws-1" }
        })
        .to_string()
        .into(),
    ))
    .await
    .unwrap();
    let mut got_cancel = false;
    for _ in 0..5 {
        let msg = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let v: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
        if v.get("id") == Some(&json!(4)) {
            assert_eq!(v["result"]["cancelled"], true);
            got_cancel = true;
            break;
        }
    }
    assert!(got_cancel);

    // 4. DesktopUiBridge pushes `desktop.ui.event` over the WebSocket!
    let bridge = gw.desktop_bridge();
    let ctx = ToolContext {
        session_id: "s-ws-1".to_string(),
        task_id: "t-ws-1".to_string(),
        platform: "desktop".to_string(),
        cwd: PathBuf::from("."),
        cancel_token: CancellationToken::new(),
        is_subagent: false,
        is_background_review: false,
    };
    let bridge_res = bridge
        .invoke("set_theme", json!({ "theme": "poseidon" }), &ctx)
        .await
        .unwrap();
    assert_eq!(bridge_res["via"], "tui_gateway");

    let mut saw_desktop_event = false;
    for _ in 0..6 {
        let msg = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let v: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
        if v.get("method") == Some(&json!("desktop.ui.event")) {
            assert_eq!(v["params"]["action"], "set_theme");
            assert_eq!(v["params"]["args"]["theme"], "poseidon");
            saw_desktop_event = true;
            break;
        }
    }
    assert!(saw_desktop_event);

    gw.shutdown();
}

#[tokio::test]
async fn test_hermes_acp_binary_stdio_jsonrpc_and_clean_stdout() {
    let mock_server = MockServer::start().await;
    let sse_body = concat!(
        "data: {\"id\":\"cmpl-acp-1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Real ACP Agent Answer!\"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"cmpl-acp-1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&mock_server)
        .await;

    let tmp_home = tempfile::tempdir().unwrap();
    let base_url = format!("{}/v1", mock_server.uri());
    std::fs::write(
        tmp_home.path().join("config.yaml"),
        format!("model:\n  default: test-model\n  provider: openai\n  base_url: \"{base_url}\"\n"),
    )
    .unwrap();

    let bin = env!("CARGO_BIN_EXE_hermes-acp");
    let mut child = Command::new(bin)
        .env("HERMES_HOME", tmp_home.path())
        .env("OPENAI_API_KEY", "sk-test-acp")
        .env("OPENAI_BASE_URL", &base_url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();

    let mut out_lines = BufReader::new(stdout).lines();

    // 1. initialize
    stdin
        .write_all(
            format!(
                "{}\n",
                json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} })
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    stdin.flush().await.unwrap();
    let init_line = tokio::time::timeout(Duration::from_secs(5), out_lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let init_val: Value =
        serde_json::from_str(&init_line).expect("stdout must contain strictly valid JSON-RPC 2.0");
    assert_eq!(init_val["jsonrpc"], "2.0");
    assert_eq!(init_val["id"], 1);
    assert_eq!(init_val["result"]["agentInfo"]["name"], "hermes-acp");

    // 2. session/new
    stdin
        .write_all(
            format!(
                "{}\n",
                json!({ "jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {} })
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    stdin.flush().await.unwrap();
    let new_line = out_lines.next_line().await.unwrap().unwrap();
    let new_val: Value = serde_json::from_str(&new_line).unwrap();
    let sid = new_val["result"]["sessionId"].as_str().unwrap().to_string();

    // 3. session/prompt executes real `AIAgent::run_conversation` against wiremock!
    stdin
        .write_all(
            format!(
                "{}\n",
                json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "session/prompt",
                    "params": { "sessionId": sid, "prompt": "hello ide" }
                })
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    stdin.flush().await.unwrap();
    let notif_line = tokio::time::timeout(Duration::from_secs(10), out_lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let notif_val: Value = serde_json::from_str(&notif_line).unwrap();
    assert_eq!(notif_val["method"], "session/update");
    assert_eq!(
        notif_val["params"]["update"]["content"]["text"],
        "Real ACP Agent Answer!"
    );
    let resp_line = out_lines.next_line().await.unwrap().unwrap();
    let resp_val: Value = serde_json::from_str(&resp_line).unwrap();
    assert_eq!(resp_val["id"], 3);
    assert_eq!(resp_val["result"]["stopReason"], "end_turn");
    assert_eq!(resp_val["result"]["text"], "Real ACP Agent Answer!");
    assert_eq!(resp_val["result"]["apiCalls"], 1);

    // 4. session/cancel
    stdin
        .write_all(
            format!(
                "{}\n",
                json!({
                    "jsonrpc": "2.0",
                    "id": 4,
                    "method": "session/cancel",
                    "params": { "sessionId": sid }
                })
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    stdin.flush().await.unwrap();
    let cancel_notif: Value =
        serde_json::from_str(&out_lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(cancel_notif["method"], "session/update");
    let cancel_resp: Value =
        serde_json::from_str(&out_lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(cancel_resp["id"], 4);
    assert_eq!(cancel_resp["result"]["cancelled"], true);

    // Close stdin so process exits cleanly, and confirm logs went to stderr.
    drop(stdin);
    let status = child.wait().await.unwrap();
    assert!(status.success());

    let mut err_lines = BufReader::new(stderr).lines();
    let first_err = err_lines.next_line().await.unwrap().unwrap_or_default();
    assert!(
        first_err.contains("[hermes-acp]"),
        "expected startup log on stderr, got: {first_err}"
    );
}

#[test]
fn test_session_rules_imports_validation() {
    let valid = json!({
        "id": "sess-imp-1",
        "source": "cli",
        "input_tokens": 120,
        "estimated_cost_usd": 0.012,
        "messages": [
            { "role": "user", "content": "hi" },
            { "role": "assistant", "content": "hello", "finish_reason": "stop" }
        ]
    });
    let bad_missing_id = json!({ "source": "cli" });
    let bad_int = json!({ "id": "sess-imp-2", "input_tokens": "not-an-int" });
    let bad_msg_role = json!({ "id": "sess-imp-3", "messages": [{ "role": "" }] });

    let res = validate_import_payload(&[valid, bad_missing_id, bad_int, bad_msg_role]);
    assert_eq!(res.accepted.len(), 1);
    assert_eq!(res.rejected.len(), 3);
    assert_eq!(res.rejected[0].0, 1);
    assert_eq!(res.rejected[1].0, 2);
    assert_eq!(res.rejected[2].0, 3);
}

#[tokio::test]
async fn test_cli_gateway_wiring_cron_store_and_live_ipc_status() {
    use hermes_cli::cli::Commands;
    use hermes_cli::subcommands::execute_subcommand;
    use hermes_gateway::daemon::GatewayRunner;
    use hermes_types::config::HermesConfig;
    use hermes_types::paths::HermesPaths;

    let tmp = tempfile::tempdir().unwrap();
    let paths = HermesPaths::from_home(tmp.path().to_path_buf());
    let mut cfg = HermesConfig::default();

    // 1. `hermes cron add` -> `list` -> `pause` -> `resume` -> `remove` via FileCronStore
    let added = execute_subcommand(
        &Commands::Cron {
            args: vec![
                "add".to_string(),
                "every 5m".to_string(),
                "check".to_string(),
                "health".to_string(),
            ],
        },
        &paths,
        &mut cfg,
    )
    .await
    .unwrap();
    let added_val: Value = serde_json::from_str(&added).unwrap();
    let job_id = added_val["id"].as_str().unwrap().to_string();

    let listed = execute_subcommand(&Commands::Cron { args: vec![] }, &paths, &mut cfg)
        .await
        .unwrap();
    let listed_val: Value = serde_json::from_str(&listed).unwrap();
    assert_eq!(listed_val["count"], 1);

    let paused = execute_subcommand(
        &Commands::Cron {
            args: vec!["pause".to_string(), job_id.clone()],
        },
        &paths,
        &mut cfg,
    )
    .await
    .unwrap();
    assert!(paused.contains("\"paused\":true"));

    let removed = execute_subcommand(
        &Commands::Cron {
            args: vec!["remove".to_string(), job_id],
        },
        &paths,
        &mut cfg,
    )
    .await
    .unwrap();
    assert!(removed.contains("\"deleted\":true"));

    // 2. `hermes gateway status` queries live `GatewayRunner` over native IPC!
    let runner = GatewayRunner::new(paths.home(), "default");
    let _ep = runner.start().await.unwrap();
    let status_out = execute_subcommand(
        &Commands::Gateway {
            args: vec!["status".to_string()],
        },
        &paths,
        &mut cfg,
    )
    .await
    .unwrap();
    let status_val: Value = serde_json::from_str(&status_out).unwrap();
    assert_eq!(status_val["ok"], true);
    assert_eq!(status_val["running"], true);
    runner.shutdown().await;
}

#[tokio::test]
async fn test_hermes_replay_cli_parse_and_trace_listing() {
    use clap::Parser;
    use hermes_cli::cli::{Cli, Commands};
    use hermes_cli::subcommands::execute_subcommand;
    use hermes_memory::replay::{ReplayStore, ReplayTraceRecord};
    use hermes_memory::sqlite::SessionDb;
    use hermes_types::config::HermesConfig;
    use hermes_types::paths::HermesPaths;

    let parsed = Cli::try_parse_from([
        "hermes",
        "replay",
        "sess-42",
        "--from-turn",
        "2",
        "--model",
        "gpt-4o-mini",
        "--compare",
        "anthropic/claude-sonnet-4",
        "--live-tools",
        "--json",
    ])
    .unwrap();
    match parsed.command {
        Some(Commands::Replay {
            session_id,
            from_turn,
            model,
            compare,
            live_tools,
            json,
        }) => {
            assert_eq!(session_id, "sess-42");
            assert_eq!(from_turn, 2);
            assert_eq!(model.as_deref(), Some("gpt-4o-mini"));
            assert_eq!(compare, vec!["anthropic/claude-sonnet-4"]);
            assert!(live_tools);
            assert!(json);
        }
        other => panic!("expected Replay command, got {other:?}"),
    }

    // Execute `hermes replay <session_id>` (trace listing mode) against real SQLite `ext_replay_traces`
    let tmp = tempfile::tempdir().unwrap();
    let paths = HermesPaths::from_home(tmp.path().to_path_buf());
    let mut cfg = HermesConfig::default();
    let db = Arc::new(SessionDb::open(paths.state_db_path(), &cfg.database).unwrap());
    let store = ReplayStore::new(db).unwrap();
    store
        .record_trace(&ReplayTraceRecord {
            session_id: "sess-42".to_string(),
            turn_index: 0,
            system_prompt_hash: "abc".to_string(),
            messages_json: "[]".to_string(),
            tool_calls_json: "[]".to_string(),
            tool_results_json: "[]".to_string(),
            model: "gpt-4o".to_string(),
            latency_ms: 120,
            input_tokens: 100,
            output_tokens: 50,
            cost_usd: 0.001,
            created_at: String::new(),
        })
        .unwrap();

    let out = execute_subcommand(
        &Commands::Replay {
            session_id: "sess-42".to_string(),
            from_turn: 0,
            model: None,
            compare: Vec::new(),
            live_tools: false,
            json: true,
        },
        &paths,
        &mut cfg,
    )
    .await
    .unwrap();
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["trace_count"], 1);
}

#[tokio::test]
async fn test_hermes_service_render_cli_parse_and_execute() {
    use clap::Parser;
    use hermes_cli::cli::{Cli, Commands};
    use hermes_cli::subcommands::execute_subcommand;
    use hermes_types::config::HermesConfig;
    use hermes_types::paths::HermesPaths;

    let parsed = Cli::try_parse_from([
        "hermes",
        "service",
        "render",
        "--platform",
        "windows",
        "--dry-run",
    ])
    .expect("parse hermes service render");

    let cmd = parsed.command.expect("service command");
    assert!(matches!(cmd, Commands::Service { .. }));

    let tmp = tempfile::tempdir().unwrap();
    let paths = HermesPaths::from_home(tmp.path().to_path_buf());
    let mut cfg = HermesConfig::default();

    let out = execute_subcommand(&cmd, &paths, &mut cfg)
        .await
        .expect("execute service render");
    let v: Value = serde_json::from_str(&out).expect("json descriptor");
    assert_eq!(v["platform"], "windows_task_scheduler");
    assert!(
        v["content"]
            .as_str()
            .unwrap_or_default()
            .contains("<LogonTrigger>")
    );
    assert_eq!(v["install_cmd"][0], "schtasks");
}

#[tokio::test]
async fn test_hermes_voice_status_cli_and_slash_commands() {
    use clap::Parser;
    use hermes_cli::cli::{Cli, Commands};
    use hermes_cli::slash::{SlashOutcome, SlashSessionState, dispatch_slash_command};
    use hermes_cli::subcommands::execute_subcommand;
    use hermes_types::config::HermesConfig;
    use hermes_types::paths::HermesPaths;

    let parsed = Cli::try_parse_from(["hermes", "voice", "status"]).expect("parse voice status");
    let cmd = parsed.command.expect("voice command");
    assert!(matches!(cmd, Commands::Voice { .. }));

    let tmp = tempfile::tempdir().unwrap();
    let paths = HermesPaths::from_home(tmp.path().to_path_buf());
    let mut cfg = HermesConfig::default();

    let out = execute_subcommand(&cmd, &paths, &mut cfg)
        .await
        .expect("execute voice status");
    let v: Value = serde_json::from_str(&out).expect("json voice status");
    assert_eq!(v["stt_model"], "whisper-1");
    assert_eq!(v["barge_in_enabled"], true);

    let mut state = SlashSessionState {
        session_id: "s-voice".to_string(),
        model: "gpt-4o".to_string(),
        reasoning: None,
        skin: "default".to_string(),
        yolo: false,
        statusbar: true,
        timestamps: false,
        verbose_level: "off".to_string(),
        paused: false,
        muted: false,
        message_count: 0,
        active_tools: Vec::new(),
        queued_prompts: Vec::new(),
        steered_prompts: Vec::new(),
    };
    assert!(matches!(
        dispatch_slash_command("/voice status", &mut state),
        Some(SlashOutcome::Output(msg)) if msg.contains("Voice pipeline")
    ));
    assert!(matches!(
        dispatch_slash_command("/wake hey hermes", &mut state),
        Some(SlashOutcome::Output(msg)) if msg.contains("hey hermes")
    ));
}
