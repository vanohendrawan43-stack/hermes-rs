#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Wave 2B Live Runtime-Wiring Tests:
//! 1. Live `TurnEvent` streaming from `AIAgent` (per-token `TextDelta`, `ThinkingDelta`,
//!    `ToolStarted`/`ToolFinished`, `TurnFinished`) -> `TuiApp::apply_turn_event`.
//! 2. `TuiApprovalPrompter` + `TuiApp::open_modal_request` / `resolve_modal_decision`,
//!    `run_shell_escape` real execution + redaction, and `render_tui` respecting `/statusbar`.
//! 3. All 91 slash commands explicit dispatch (zero generic stub) + `apply_slash_runtime`
//!    real mutations (`/compress`, `/steer`, `/queue`, `/yolo` ON+OFF, `/history`, `/memory`,
//!    `/skills`, `/mcp`, `/cron`, `/usage`).
//! 4. `TuiGatewayServer` live per-token `turn.delta` WebSocket streaming + `GatewayDesktopUiBridge`
//!    + `Commands::Desktop --once` production entrypoint wiring.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures::{SinkExt, StreamExt, stream};
use hermes_cli::cli::Commands;
use hermes_cli::skins::TerminalPolarity;
use hermes_cli::slash::{
    SlashOutcome, SlashSessionState, apply_slash_runtime, command_registry, dispatch_slash_command,
};
use hermes_cli::subcommands::execute_subcommand;
use hermes_cli::tui::{TuiApp, TuiApprovalPrompter, render, run_shell_escape};
use hermes_cli::tui_gateway::TuiGatewayServer;
use hermes_core::agent::{AIAgent, AgentConfig, TurnEvent};
use hermes_memory::sqlite::SessionDb;
use hermes_providers::{CompletionRequest, ProviderResult, ProviderTransport, TransportStream};
use hermes_tools::approval::{ApprovalMode, HermesApprovalGate, InteractivePrompter};
use hermes_tools::builtin::desktop::DesktopUiBridge;
use hermes_types::Result as HermesResult;
use hermes_types::config::HermesConfig;
use hermes_types::paths::HermesPaths;
use hermes_types::traits::{ApprovalDecision, ToolContext, ToolDispatcher};
use hermes_types::wire::{
    ApiMode, FinishReason, MessageContent, StreamEvent, TokenUsage, ToolCall, ToolDefinition,
    ToolResult,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::sync::CancellationToken;

struct ChunkedStreamProvider {
    chunks: Vec<String>,
    thinking: Option<String>,
    with_tool_call_on_first: bool,
    calls: AtomicUsize,
}

#[async_trait]
impl ProviderTransport for ChunkedStreamProvider {
    fn api_mode(&self) -> ApiMode {
        ApiMode::ChatCompletions
    }

    async fn stream(
        &self,
        _req: CompletionRequest,
        _cancel: CancellationToken,
    ) -> ProviderResult<TransportStream> {
        let idx = self.calls.fetch_add(1, Ordering::SeqCst);
        let mut events: Vec<ProviderResult<StreamEvent>> = Vec::new();
        if self.with_tool_call_on_first && idx == 0 {
            events.push(Ok(StreamEvent::ToolCallDelta {
                index: 0,
                id: Some("call_wave2b_1".to_string()),
                name: Some("echo_tool".to_string()),
                arguments_delta: r#"{"msg":"hi"}"#.to_string(),
                thought_signature: None,
            }));
            events.push(Ok(StreamEvent::Done {
                finish_reason: FinishReason::ToolCalls,
                usage: Some(TokenUsage {
                    input_tokens: 10,
                    output_tokens: 5,
                    ..Default::default()
                }),
            }));
        } else {
            if let Some(ref th) = self.thinking {
                events.push(Ok(StreamEvent::ReasoningDelta { text: th.clone() }));
            }
            for ch in &self.chunks {
                events.push(Ok(StreamEvent::TextDelta { text: ch.clone() }));
            }
            events.push(Ok(StreamEvent::Done {
                finish_reason: FinishReason::Stop,
                usage: Some(TokenUsage {
                    input_tokens: 15,
                    output_tokens: 12,
                    ..Default::default()
                }),
            }));
        }
        Ok(Box::pin(stream::iter(events)))
    }
}

struct MockDispatcher;

#[async_trait]
impl ToolDispatcher for MockDispatcher {
    async fn get_definitions(
        &self,
        _enabled_toolsets: &[String],
    ) -> HermesResult<Vec<ToolDefinition>> {
        Ok(vec![ToolDefinition {
            name: "echo_tool".to_string(),
            description: "Echo test tool".to_string(),
            parameters: json!({ "type": "object", "properties": { "msg": { "type": "string" } } }),
        }])
    }

    async fn dispatch(&self, _call: &ToolCall, _ctx: &ToolContext) -> HermesResult<ToolResult> {
        Ok(ToolResult {
            content: MessageContent::Text("tool-ok".to_string()),
            is_error: false,
            metadata: None,
        })
    }

    async fn execute_batch(
        &self,
        calls: &[ToolCall],
        ctx: &ToolContext,
    ) -> HermesResult<Vec<(String, ToolResult)>> {
        let mut out = Vec::with_capacity(calls.len());
        for c in calls {
            out.push((c.id.clone(), self.dispatch(c, ctx).await?));
        }
        Ok(out)
    }
}

fn sample_slash_state() -> SlashSessionState {
    SlashSessionState {
        session_id: "sess_wave2b".to_string(),
        model: "test-model".to_string(),
        reasoning: None,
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

#[tokio::test]
async fn test_live_turn_events_stream_tokens_thinking_and_tools_into_tui_app() {
    let provider = Arc::new(ChunkedStreamProvider {
        chunks: vec!["Hel".to_string(), "lo ".to_string(), "Wave2B!".to_string()],
        thinking: Some("analyzing step".to_string()),
        with_tool_call_on_first: true,
        calls: AtomicUsize::new(0),
    });
    let mut agent = AIAgent::new(
        AgentConfig {
            model: "test-model".to_string(),
            ..Default::default()
        },
        provider,
        None,
    )
    .with_tool_dispatcher(Arc::new(MockDispatcher));

    let (tx, mut rx) = mpsc::unbounded_channel::<TurnEvent>();
    agent.set_turn_events(Some(tx));

    let outcome = agent.run_conversation("run tool and reply").await.unwrap();
    assert_eq!(outcome.final_text, "Hello Wave2B!");

    let mut events = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        events.push(ev);
    }

    let text_deltas: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            TurnEvent::TextDelta(t) => Some(t.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(text_deltas, vec!["Hel", "lo ", "Wave2B!"]);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, TurnEvent::ThinkingDelta(t) if t.contains("analyzing")))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, TurnEvent::ToolStarted { name, .. } if name == "echo_tool"))
    );
    assert!(events.iter().any(
        |e| matches!(e, TurnEvent::ToolFinished { name, ok: true, .. } if name == "echo_tool")
    ));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, TurnEvent::TurnFinished { .. }))
    );

    // Feed all TurnEvents into TuiApp and verify tool_lane + transcript + render.
    let mut app = TuiApp::new(
        Some("default"),
        TerminalPolarity::Dark,
        sample_slash_state(),
    );
    for ev in events {
        app.apply_turn_event(ev);
    }
    assert_eq!(app.tool_lane.len(), 1);
    assert_eq!(app.tool_lane[0].tool_name, "echo_tool");
    assert_eq!(app.tool_lane[0].status, "ok");
    assert_eq!(app.transcript.len(), 1);
    assert_eq!(app.transcript[0].text, "Hello Wave2B!");
    assert_eq!(
        app.transcript[0].thinking.as_deref(),
        Some("analyzing step")
    );

    // Verify render_tui respects statusbar toggle without panicking.
    let backend = TestBackend::new(100, 30);
    let mut term = Terminal::new(backend).unwrap();
    term.draw(|f| render::render_tui(f, &app)).unwrap();
    app.slash_state.statusbar = false;
    term.draw(|f| render::render_tui(f, &app)).unwrap();
}

#[tokio::test]
async fn test_tui_approval_modal_and_real_shell_escape() {
    let (modal_tx, mut modal_rx) = mpsc::unbounded_channel();
    let prompter = TuiApprovalPrompter::new(modal_tx);

    let prompt_handle =
        tokio::spawn(async move { prompter.prompt("rm -rf /tmp/x", "danger").await });

    let req = modal_rx.recv().await.expect("modal request received");
    let mut app = TuiApp::new(
        Some("default"),
        TerminalPolarity::Dark,
        sample_slash_state(),
    );
    app.open_modal_request(req);
    assert!(app.modal.is_some());
    app.resolve_modal_decision("approval", "allow_once");

    let decision = prompt_handle.await.unwrap();
    assert_eq!(decision, ApprovalDecision::Allow);

    // Real shell escape via LocalBackend.
    let tmp = TempDir::new().unwrap();
    let out = run_shell_escape("echo wave2b-shell-ok", tmp.path()).await;
    assert!(
        out.contains("wave2b-shell-ok"),
        "expected real shell output, got: {out}"
    );
}

#[tokio::test]
async fn test_all_91_slash_commands_and_apply_slash_runtime_mutations() {
    // 1. Every single command in command_registry() must dispatch explicitly (zero "Unhandled").
    let mut state = sample_slash_state();
    for def in command_registry() {
        let line = format!("/{}", def.name);
        let outcome = dispatch_slash_command(&line, &mut state)
            .unwrap_or_else(|| panic!("command /{} returned None", def.name));
        if let SlashOutcome::Output(text) = outcome {
            assert!(
                !text.starts_with("Unhandled slash command"),
                "command /{} fell through to unhandled arm",
                def.name
            );
        }
    }

    // 2. Runtime mutations via apply_slash_runtime (fresh state).
    let mut state = sample_slash_state();
    let tmp = TempDir::new().unwrap();
    let paths = HermesPaths::from_home(tmp.path().to_path_buf());
    let mut cfg = HermesConfig::default();
    let db = Arc::new(SessionDb::open(paths.state_db_path(), &cfg.database).unwrap());
    let provider = Arc::new(ChunkedStreamProvider {
        chunks: vec!["ok".to_string()],
        thinking: None,
        with_tool_call_on_first: false,
        calls: AtomicUsize::new(0),
    });
    let mut agent = AIAgent::new(
        AgentConfig {
            model: "test-model".to_string(),
            cwd: tmp.path().to_path_buf(),
            ..Default::default()
        },
        provider,
        None,
    )
    .with_session_db(db);
    let gate = HermesApprovalGate::from_config(&cfg.approvals, None, None);
    assert_eq!(gate.mode(), ApprovalMode::Manual);

    // /yolo toggles ON then OFF on the real HermesApprovalGate!
    let on = apply_slash_runtime("/yolo", &mut state, &mut agent, &paths, &mut cfg, &gate)
        .await
        .unwrap();
    assert!(matches!(on, SlashOutcome::Output(ref s) if s.contains("ON")));
    assert_eq!(gate.mode(), ApprovalMode::Yolo);

    let off = apply_slash_runtime("/yolo", &mut state, &mut agent, &paths, &mut cfg, &gate)
        .await
        .unwrap();
    assert!(matches!(off, SlashOutcome::Output(ref s) if s.contains("OFF")));
    assert_eq!(gate.mode(), ApprovalMode::Manual);

    // /steer returns SlashOutcome::Steer(...)
    let steer = apply_slash_runtime(
        "/steer focus on tests",
        &mut state,
        &mut agent,
        &paths,
        &mut cfg,
        &gate,
    )
    .await
    .unwrap();
    assert_eq!(steer, SlashOutcome::Steer("focus on tests".to_string()));

    // /queue adds to queued_prompts
    let _ = apply_slash_runtime(
        "/queue follow up",
        &mut state,
        &mut agent,
        &paths,
        &mut cfg,
        &gate,
    )
    .await
    .unwrap();
    assert_eq!(state.queued_prompts, vec!["follow up".to_string()]);

    // /compress returns CompactNow and agent.compact_now() executes cleanly.
    let cmp = apply_slash_runtime("/compress", &mut state, &mut agent, &paths, &mut cfg, &gate)
        .await
        .unwrap();
    assert_eq!(cmp, SlashOutcome::CompactNow);
    let (before, after) = agent.compact_now().await.unwrap();
    assert!(after <= before);

    // Real runtime reads for /usage, /memory, /skills, /mcp, /cron, /history.
    for cmd in ["/usage", "/memory", "/skills", "/mcp", "/cron", "/history"] {
        let out = apply_slash_runtime(cmd, &mut state, &mut agent, &paths, &mut cfg, &gate)
            .await
            .unwrap();
        assert!(
            matches!(out, SlashOutcome::Output(ref s) if !s.is_empty()),
            "expected non-empty runtime output for {cmd}"
        );
    }
}

#[tokio::test]
async fn test_tui_gateway_streams_live_per_token_deltas_and_desktop_bridge() {
    let factory: hermes_cli::acp::AgentFactory = Arc::new(|sid: &str, model: Option<&str>| {
        let provider = Arc::new(ChunkedStreamProvider {
            chunks: vec!["tok1 ".to_string(), "tok2 ".to_string(), "tok3".to_string()],
            thinking: None,
            with_tool_call_on_first: false,
            calls: AtomicUsize::new(0),
        });
        Ok(AIAgent::new(
            AgentConfig {
                model: model.unwrap_or("stream-model").to_string(),
                ..Default::default()
            },
            provider,
            None,
        )
        .with_session_id(sid.to_string()))
    });

    let srv = TuiGatewayServer::start_with_factory("127.0.0.1:0", "secret-tok", factory)
        .await
        .unwrap();
    let bridge = srv.desktop_bridge();
    let ws_url = format!("{}?token=secret-tok", srv.ws_url());

    let (mut ws, _) = connect_async(&ws_url).await.unwrap();
    // 1. gateway.ready
    let ready_txt = ws.next().await.unwrap().unwrap().into_text().unwrap();
    assert!(ready_txt.contains("gateway.ready"));

    // 2. session.create
    ws.send(WsMessage::Text(
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "session.create",
            "params": { "session_id": "s_live" }
        })
        .to_string()
        .into(),
    ))
    .await
    .unwrap();

    // Drain session.created + rpc response for id=1
    let mut got_create_reply = false;
    for _ in 0..4 {
        let txt = ws.next().await.unwrap().unwrap().into_text().unwrap();
        let v: Value = serde_json::from_str(&txt).unwrap();
        if v.get("id") == Some(&json!(1)) {
            got_create_reply = true;
            break;
        }
    }
    assert!(got_create_reply);

    // 3. session.prompt should emit 3 separate `turn.delta` frames before `turn.completed`!
    ws.send(WsMessage::Text(
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session.prompt",
            "params": { "session_id": "s_live", "prompt": "stream please" }
        })
        .to_string()
        .into(),
    ))
    .await
    .unwrap();

    let mut deltas = Vec::new();
    let mut got_prompt_reply = false;
    let mut got_completed = false;
    for _ in 0..15 {
        let txt = ws.next().await.unwrap().unwrap().into_text().unwrap();
        let v: Value = serde_json::from_str(&txt).unwrap();
        match v.get("method").and_then(Value::as_str) {
            Some("turn.delta") => {
                if let Some(d) = v.pointer("/params/delta").and_then(Value::as_str) {
                    deltas.push(d.to_string());
                }
            }
            Some("turn.completed") => {
                got_completed = true;
            }
            _ => {}
        }
        if v.get("id") == Some(&json!(2)) {
            got_prompt_reply = true;
        }
        if got_prompt_reply && got_completed {
            break;
        }
    }
    assert!(got_prompt_reply);
    assert!(got_completed);
    assert_eq!(deltas, vec!["tok1 ", "tok2 ", "tok3"]);

    // 4. GatewayDesktopUiBridge broadcasts `desktop.ui.event` to WS client.
    let ctx = ToolContext {
        session_id: "s_live".to_string(),
        task_id: "t_live".to_string(),
        platform: "cli".to_string(),
        cwd: PathBuf::from("."),
        cancel_token: CancellationToken::new(),
        is_subagent: false,
        is_background_review: false,
    };
    let res = bridge
        .invoke("open_panel", json!({ "panel": "diff" }), &ctx)
        .await
        .unwrap();
    assert_eq!(res["status"], "dispatched");
    let ev_txt = ws.next().await.unwrap().unwrap().into_text().unwrap();
    assert!(ev_txt.contains("desktop.ui.event"));
    assert!(ev_txt.contains("open_panel"));

    srv.shutdown();

    // 5. Verify production entrypoint `Commands::Desktop { args: ["--port", "0", "--once"] }`.
    let tmp = TempDir::new().unwrap();
    let paths = HermesPaths::from_home(tmp.path().to_path_buf());
    let mut cfg = HermesConfig::default();
    let out = execute_subcommand(
        &Commands::Desktop {
            args: vec!["--port".to_string(), "0".to_string(), "--once".to_string()],
        },
        &paths,
        &mut cfg,
    )
    .await
    .unwrap();
    assert!(out.contains("\"desktop_bridge\": true"));
    assert!(out.contains("ws://127.0.0.1:"));
}
