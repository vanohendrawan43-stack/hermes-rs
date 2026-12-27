#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Wave 6 TUI Log Isolation, Ctrl+L Redraw, Token-Budgeted Tail Protection & Emergency Overflow Compaction Tests:
//! 1. `set_log_file_redirect(Some(path))` writes secret-redacted `log_stderr` lines to file
//!    without printing to `stderr`, and `set_log_file_redirect(None)` restores state.
//! 2. `Ctrl+L` and `/redraw` return `TuiAction::Redraw`.
//! 3. 12-message conversation (under `protect_last_n: 20`) with 8 huge `Role::Tool` outputs
//!    (>600k chars total): `demote_stale_tail_tools` & `emergency_compact` shrink tokens below
//!    `target_tokens` while keeping valid message order & latest user/assistant messages.
//! 4. `AIAgent::run_conversation` recovers from `HTTP 400 context_length_exceeded` on attempt 1
//!    via `emergency_compact` and succeeds (`Ok`) on attempt 2.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use futures::stream;
use hermes_cli::skins::TerminalPolarity;
use hermes_cli::slash::SlashSessionState;
use hermes_cli::tui::{TuiAction, TuiApp};
use hermes_core::agent::{AIAgent, AgentConfig};
use hermes_core::compaction::{
    ContextCompressor, demote_stale_tail_tools, emergency_compact, truncate_head_tail,
};
use hermes_providers::{
    CompletionRequest, ProviderError, ProviderResult, ProviderTransport, TransportStream,
};
use hermes_types::redaction::{log_file_redirect, log_stderr, set_log_file_redirect};
use hermes_types::wire::{
    ApiMode, FinishReason, Message, MessageContent, Role, StreamEvent, TokenUsage, ToolCall,
    ToolCallFunction,
};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn sample_slash_state() -> SlashSessionState {
    SlashSessionState {
        session_id: "sess_wave6".to_string(),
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
        active_tools: Vec::new(),
        queued_prompts: Vec::new(),
        steered_prompts: Vec::new(),
    }
}

#[test]
fn test_wave6_log_file_redirect_redacts_secrets_and_restores_stderr() {
    let tmp = TempDir::new().unwrap();
    let log_path = tmp.path().join("logs").join("tui.log");

    set_log_file_redirect(Some(log_path.clone()));
    assert_eq!(log_file_redirect(), Some(log_path.clone()));

    log_stderr(
        "WARN",
        "tui",
        "connecting with key sk-ant-api03-secretvalue1234567890abcdef",
    );

    set_log_file_redirect(None);
    assert_eq!(log_file_redirect(), None);

    let contents = std::fs::read_to_string(&log_path).unwrap();
    assert!(contents.contains("[") && contents.contains("WARN tui"));
    assert!(
        !contents.contains("sk-ant-api03-secretvalue1234567890abcdef"),
        "redirected tui.log must still redact secrets"
    );
}

#[test]
fn test_wave6_tui_ctrl_l_and_redraw_command_return_redraw_action() {
    let mut app = TuiApp::new(
        Some("default"),
        TerminalPolarity::Dark,
        sample_slash_state(),
    );
    let act = app.handle_key_event(KeyEvent {
        code: KeyCode::Char('l'),
        modifiers: KeyModifiers::CONTROL,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    });
    assert_eq!(act, TuiAction::Redraw);

    app.composer.set_buffer("/redraw");
    let act2 = app.handle_key_event(KeyEvent {
        code: KeyCode::Enter,
        modifiers: KeyModifiers::NONE,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    });
    assert_eq!(act2, TuiAction::Redraw);
}

fn build_short_giant_tail_messages() -> Vec<Message> {
    let mut msgs = vec![
        Message::system("You are Hermes."),
        Message::user("Inspect these 8 massive files."),
    ];
    let big_blob = "X".repeat(80_000);
    // 1 assistant tool_calls message with 8 calls + 8 giant Role::Tool results (640,000 chars total!)
    let calls: Vec<ToolCall> = (0..8)
        .map(|i| ToolCall {
            id: format!("call_{i}"),
            call_type: "function".to_string(),
            function: ToolCallFunction {
                name: "read_file".to_string(),
                arguments: format!(r#"{{"path":"file_{i}.txt"}}"#),
            },
            thought_signature: None,
            extra: BTreeMap::new(),
        })
        .collect();
    let mut asst = Message::assistant("");
    asst.tool_calls = Some(calls);
    msgs.push(asst);
    for i in 0..8 {
        msgs.push(Message::tool_result(
            format!("call_{i}"),
            "read_file",
            MessageContent::Text(format!("file_{i}: {big_blob}")),
        ));
    }
    msgs.push(Message::assistant("Here is my latest summary."));
    assert_eq!(msgs.len(), 12);
    msgs
}

#[test]
fn test_wave6_demote_stale_tail_tools_and_emergency_compact_shrink_huge_short_tail() {
    let msgs = build_short_giant_tail_messages();
    let before = ContextCompressor::estimate_tokens(&msgs);
    assert!(before > 150_000, "expected >150k tokens, got {before}");

    let target = 25_000;
    let demoted = demote_stale_tail_tools(&msgs, target);
    let after_demote = ContextCompressor::estimate_tokens(&demoted);
    assert!(
        after_demote <= target,
        "demote_stale_tail_tools must bring tokens <= {target}, got {after_demote}"
    );
    assert!(
        demoted.iter().any(|m| m.role == Role::Tool
            && m.content
                .as_ref()
                .is_some_and(|c| c.as_text().contains("demoted for context budget"))),
        "oldest tool outputs should be demoted with budget marker"
    );

    let emergency = emergency_compact(&msgs, 10_000);
    let after_emergency = ContextCompressor::estimate_tokens(&emergency);
    assert!(
        after_emergency <= 10_000,
        "emergency_compact must shrink tokens <= 10000, got {after_emergency}"
    );
    assert!(
        emergency
            .last()
            .and_then(|m| m.content.as_ref())
            .is_some_and(|c| c.as_text().contains("latest summary")),
        "latest assistant message must be preserved"
    );

    // Also verify truncate_head_tail keeps both head & tail safely.
    let truncated = truncate_head_tail(&format!("HEAD_{}_TAIL", "a".repeat(5000)), 500);
    assert!(truncated.starts_with("HEAD_"));
    assert!(truncated.ends_with("_TAIL"));
    assert!(truncated.contains("truncated"));
}

struct OverflowOnceProvider {
    calls: AtomicUsize,
}

#[async_trait]
impl ProviderTransport for OverflowOnceProvider {
    fn api_mode(&self) -> ApiMode {
        ApiMode::ChatCompletions
    }

    async fn stream(
        &self,
        req: CompletionRequest,
        _cancel: CancellationToken,
    ) -> ProviderResult<TransportStream> {
        let attempt = self.calls.fetch_add(1, Ordering::SeqCst);
        let est = ContextCompressor::estimate_tokens(&req.messages);
        if attempt == 0 || est > 25_000 {
            return Err(ProviderError::Http {
                status: 400,
                message: format!(
                    "context_length_exceeded: maximum context length exceeded (got ~{est} tokens)"
                ),
                retryable: false,
            });
        }
        Ok(Box::pin(stream::iter(vec![
            Ok(StreamEvent::TextDelta {
                text: "Recovered after emergency compaction!".to_string(),
            }),
            Ok(StreamEvent::Done {
                finish_reason: FinishReason::Stop,
                usage: Some(TokenUsage {
                    input_tokens: est as u64,
                    output_tokens: 10,
                    ..Default::default()
                }),
            }),
        ])))
    }
}

#[tokio::test]
async fn test_wave6_loop_runner_overflow_triggers_emergency_compact_and_retries_ok() {
    let provider = Arc::new(OverflowOnceProvider {
        calls: AtomicUsize::new(0),
    });
    let mut agent = AIAgent::new(
        AgentConfig {
            model: "test-model".to_string(),
            context_length: 32_000,
            max_tokens: Some(4096),
            ..Default::default()
        },
        Arc::clone(&provider) as Arc<dyn ProviderTransport>,
        None,
    );
    // Seed a 12-message short history with 640k chars of tool outputs (below protect_last_n: 20).
    agent.messages = build_short_giant_tail_messages();

    let outcome = agent.run_conversation("continue please").await.unwrap();
    assert_eq!(outcome.final_text, "Recovered after emergency compaction!");
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        2,
        "provider should be called twice: 400 overflow -> emergency_compact -> retry ok"
    );
}
