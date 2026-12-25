#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures::stream;
use hermes_core::agent::{AIAgent, AgentConfig};
use hermes_core::sanitize::{StreamingThinkScrubber, repair_tool_call_arguments};
use hermes_core::session_rules_core::{
    ContinuationReason, evaluate_safe_continuation, is_usable_checkpoint, mint_tool_call_uids,
    without_checkpoints,
};
use hermes_core::state_machine::join_truncated_parts;
use hermes_core::subagents::{LocalSubagentRunner, filter_child_tools};
use hermes_memory::files::{MemoryOp, MemoryStore, MemoryTarget};
use hermes_memory::sqlite::SessionDb;
use hermes_providers::{
    CompletionRequest, ProviderError, ProviderResult, ProviderTransport, TransportStream,
};
use hermes_types::config::{CompressionConfig, DelegationConfig};
use hermes_types::traits::{
    AuxiliaryLlm, AuxiliaryLlmRequest, SubagentRunner, SubagentTaskRequest, ToolContext,
    ToolDispatcher,
};
use hermes_types::wire::{
    ApiMode, FinishReason, Message, StreamEvent, TokenUsage, ToolCall, ToolCallFunction,
    ToolDefinition, ToolResult,
};
use parking_lot::Mutex;
use serde_json::json;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

enum ScriptedStep {
    Events(Vec<StreamEvent>),
    Error(ProviderError),
    WaitCancelThenError,
}

struct ScriptedTransport {
    steps: Mutex<VecDeque<ScriptedStep>>,
    seen_requests: Mutex<Vec<CompletionRequest>>,
}

impl ScriptedTransport {
    fn new(steps: Vec<ScriptedStep>) -> Self {
        Self {
            steps: Mutex::new(VecDeque::from(steps)),
            seen_requests: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl ProviderTransport for ScriptedTransport {
    fn api_mode(&self) -> ApiMode {
        ApiMode::ChatCompletions
    }

    async fn stream(
        &self,
        request: CompletionRequest,
        cancel: CancellationToken,
    ) -> ProviderResult<TransportStream> {
        self.seen_requests.lock().push(request);
        let step = self.steps.lock().pop_front().unwrap_or_else(|| {
            ScriptedStep::Events(vec![StreamEvent::Done {
                finish_reason: FinishReason::Stop,
                usage: None,
            }])
        });

        match step {
            ScriptedStep::Events(evs) => Ok(Box::pin(stream::iter(evs.into_iter().map(Ok)))),
            ScriptedStep::Error(e) => Err(e),
            ScriptedStep::WaitCancelThenError => {
                cancel.cancelled().await;
                Err(ProviderError::Cancelled)
            }
        }
    }
}

struct VerifyingDispatcher {
    db: Arc<SessionDb>,
    session_id: String,
    verified_asst_persisted_before_tool: AtomicBool,
}

#[async_trait]
impl ToolDispatcher for VerifyingDispatcher {
    async fn get_definitions(
        &self,
        _enabled: &[String],
    ) -> hermes_types::Result<Vec<ToolDefinition>> {
        Ok(vec![ToolDefinition {
            name: "read_file".to_string(),
            description: "Read file".to_string(),
            parameters: json!({"type": "object"}),
        }])
    }

    async fn dispatch(
        &self,
        call: &ToolCall,
        _ctx: &ToolContext,
    ) -> hermes_types::Result<ToolResult> {
        Ok(ToolResult::text(format!("ran {}", call.function.name)))
    }

    async fn execute_batch(
        &self,
        calls: &[ToolCall],
        _ctx: &ToolContext,
    ) -> hermes_types::Result<Vec<(String, ToolResult)>> {
        // DURABILITY INVARIANT CHECK: Assistant tool-call message MUST already be in SessionDb!
        let persisted = self.db.get_messages(&self.session_id).unwrap();
        let has_asst_tc = persisted
            .iter()
            .any(|m| m.tool_calls.as_ref().is_some_and(|v| !v.is_empty()));
        self.verified_asst_persisted_before_tool
            .store(has_asst_tc, Ordering::SeqCst);

        // Also verify malformed JSON argument was repaired before reaching tool!
        let parsed: serde_json::Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(parsed["path"], "Cargo.toml");

        Ok(calls
            .iter()
            .map(|c| (c.id.clone(), ToolResult::text("version = \"1.0.6\"")))
            .collect())
    }
}

struct MockAuxLlm {
    calls: AtomicUsize,
}

#[async_trait]
impl AuxiliaryLlm for MockAuxLlm {
    async fn call_llm(&self, _request: AuxiliaryLlmRequest) -> hermes_types::Result<Message> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(Message::assistant("Compacted summary of earlier turns."))
    }
}

#[tokio::test]
async fn test_e2e_tool_loop_durability_memory_and_think_stripping() {
    let tmp = TempDir::new().unwrap();
    let db = Arc::new(SessionDb::open_in_memory().unwrap());
    let sid = "20261225_100500_aabbcc";
    db.create_session(
        sid,
        "local",
        Some("cli"),
        None,
        None,
        Some("claude"),
        None,
        None,
    )
    .unwrap();

    let mut mem = MemoryStore::with_defaults(tmp.path().join("memories"));
    mem.apply_operations(
        MemoryTarget::Memory,
        &[MemoryOp::Add {
            content: "Workspace is d:/hermes-rs".to_string(),
        }],
    )
    .unwrap();
    mem.load_from_disk().unwrap();

    let transport = Arc::new(ScriptedTransport::new(vec![
        // Round 1: assistant calls read_file with malformed trailing-comma JSON
        ScriptedStep::Events(vec![
            StreamEvent::ToolCallDelta {
                index: 0,
                id: Some("call_1".to_string()),
                name: Some("read_file".to_string()),
                arguments_delta: r#"{"path":"Cargo.toml",}"#.to_string(),
                thought_signature: None,
            },
            StreamEvent::Done {
                finish_reason: FinishReason::ToolCalls,
                usage: Some(TokenUsage {
                    input_tokens: 100,
                    output_tokens: 20,
                    ..Default::default()
                }),
            },
        ]),
        // Round 2: assistant replies with <think> block that must be scrubbed
        ScriptedStep::Events(vec![
            StreamEvent::TextDelta {
                text: "<think>secret reasoning</think>The version is 1.0.6.".to_string(),
            },
            StreamEvent::Done {
                finish_reason: FinishReason::Stop,
                usage: Some(TokenUsage {
                    input_tokens: 150,
                    output_tokens: 15,
                    ..Default::default()
                }),
            },
        ]),
    ]));

    let dispatcher = Arc::new(VerifyingDispatcher {
        db: db.clone(),
        session_id: sid.to_string(),
        verified_asst_persisted_before_tool: AtomicBool::new(false),
    });

    let mut agent = AIAgent::new(AgentConfig::default(), transport.clone(), None)
        .with_session_id(sid)
        .with_session_db(db.clone())
        .with_memory_store(mem)
        .with_tool_dispatcher(dispatcher.clone());

    let outcome = agent
        .run_conversation("What version is in Cargo.toml?")
        .await
        .unwrap();
    assert_eq!(outcome.final_text, "The version is 1.0.6.");
    assert_eq!(outcome.finish_reason, FinishReason::Stop);
    assert_eq!(outcome.api_calls, 2);
    assert_eq!(outcome.tool_iterations, 1);
    assert_eq!(outcome.usage.input_tokens, 250);
    assert!(
        dispatcher
            .verified_asst_persisted_before_tool
            .load(Ordering::SeqCst)
    );

    // System prompt included the frozen MEMORY.md block
    let first_req = &transport.seen_requests.lock()[0];
    assert!(
        first_req.messages[0]
            .content
            .as_ref()
            .unwrap()
            .as_text()
            .contains("Workspace is d:/hermes-rs")
    );
}

#[tokio::test]
async fn test_e2e_truncation_32_char_overlap_stitching() {
    let transport = Arc::new(ScriptedTransport::new(vec![
        ScriptedStep::Events(vec![
            StreamEvent::TextDelta {
                text: "The quick brown fox jumps over the lazy dog.".to_string(),
            },
            StreamEvent::Done {
                finish_reason: FinishReason::Length,
                usage: None,
            },
        ]),
        ScriptedStep::Events(vec![
            StreamEvent::TextDelta {
                text: "jumps over the lazy dog. And runs away.".to_string(),
            },
            StreamEvent::Done {
                finish_reason: FinishReason::Stop,
                usage: None,
            },
        ]),
    ]));

    let mut agent = AIAgent::new(AgentConfig::default(), transport, None);
    let outcome = agent.run_conversation("Tell a story").await.unwrap();
    assert_eq!(
        outcome.final_text,
        "The quick brown fox jumps over the lazy dog. And runs away."
    );
    assert_eq!(outcome.api_calls, 2);
    // Temporary continuation fragment/nudge messages were collapsed cleanly:
    // system + user + final assistant = 3 messages
    assert_eq!(agent.messages.len(), 3);
}

#[tokio::test]
async fn test_e2e_429_retry_and_context_overflow_auto_compaction() {
    let aux = Arc::new(MockAuxLlm {
        calls: AtomicUsize::new(0),
    });
    let transport = Arc::new(ScriptedTransport::new(vec![
        // 1. Transient 429 -> retried automatically
        ScriptedStep::Error(ProviderError::Http {
            status: 429,
            message: "rate limited".to_string(),
            retryable: true,
        }),
        // 2. Context overflow -> triggers ContextCompressor via AuxiliaryLlm + retries
        ScriptedStep::Error(ProviderError::Http {
            status: 400,
            message: "maximum context length exceeded".to_string(),
            retryable: false,
        }),
        // 3. Succeeds after compaction
        ScriptedStep::Events(vec![
            StreamEvent::TextDelta {
                text: "Recovered after compaction!".to_string(),
            },
            StreamEvent::Done {
                finish_reason: FinishReason::Stop,
                usage: None,
            },
        ]),
    ]));

    let cfg = AgentConfig {
        compression: CompressionConfig {
            enabled: true,
            threshold_percent: 0.99, // do not preflight-compress; let 400 overflow trigger it
            protect_first_n: 2,
            protect_last_n: 2,
            summary_target_ratio: 0.20,
            micro_compact_enabled: false,
            proactive_prune_tokens: 0,
        },
        ..Default::default()
    };

    let mut agent = AIAgent::new(cfg, transport, Some(aux.clone()));
    agent.messages.push(Message::system("sys"));
    for i in 0..8 {
        agent
            .messages
            .push(Message::user(format!("turn {i} payload")));
        agent
            .messages
            .push(Message::assistant(format!("reply {i} payload")));
    }

    let outcome = agent.run_conversation("Final question").await.unwrap();
    assert_eq!(outcome.final_text, "Recovered after compaction!");
    assert_eq!(outcome.api_calls, 3);
    assert_eq!(aux.calls.load(Ordering::Relaxed), 1);
    assert!(agent.messages.iter().any(|m| m.compressed_summary));
}

#[tokio::test]
async fn test_e2e_redirect_aborts_only_http_and_drains_steer() {
    let transport = Arc::new(ScriptedTransport::new(vec![
        // Request 1 hangs until redirect() cancels request_token
        ScriptedStep::WaitCancelThenError,
        // Request 2 succeeds after steer is drained into messages
        ScriptedStep::Events(vec![
            StreamEvent::TextDelta {
                text: "Pivoted to Rust!".to_string(),
            },
            StreamEvent::Done {
                finish_reason: FinishReason::Stop,
                usage: None,
            },
        ]),
    ]));

    let mut agent = AIAgent::new(AgentConfig::default(), transport.clone(), None);
    let interrupts = agent.interrupts.clone();

    let redirector = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        interrupts.redirect("Actually answer in Rust");
    });

    let outcome = agent.run_conversation("Write in Python").await.unwrap();
    redirector.await.unwrap();

    assert_eq!(outcome.final_text, "Pivoted to Rust!");
    assert_eq!(outcome.api_calls, 2);
    // Verify second request included the redirected steer message
    let req2 = &transport.seen_requests.lock()[1];
    assert!(req2.messages.iter().any(|m| {
        m.content
            .as_ref()
            .is_some_and(|c| c.as_text().contains("Actually answer in Rust"))
    }));
}

#[tokio::test]
async fn test_parallel_subagent_wave_blocking_and_cancellation() {
    // DELEGATE_BLOCKED_TOOLS filtering
    let tools = vec![
        "read_file".to_string(),
        "delegate_task".to_string(),
        "memory".to_string(),
        "clarify".to_string(),
    ];
    assert_eq!(filter_child_tools(&tools, None), vec!["read_file"]);
    assert_eq!(
        filter_child_tools(&tools, Some("orchestrator")),
        vec!["read_file", "delegate_task"]
    );

    // Parallel wave of 3 subagents
    let transport = Arc::new(ScriptedTransport::new(vec![
        ScriptedStep::Events(vec![
            StreamEvent::TextDelta {
                text: "child-1 done".to_string(),
            },
            StreamEvent::Done {
                finish_reason: FinishReason::Stop,
                usage: None,
            },
        ]),
        ScriptedStep::Events(vec![
            StreamEvent::TextDelta {
                text: "child-2 done".to_string(),
            },
            StreamEvent::Done {
                finish_reason: FinishReason::Stop,
                usage: None,
            },
        ]),
        ScriptedStep::Events(vec![
            StreamEvent::TextDelta {
                text: "child-3 done".to_string(),
            },
            StreamEvent::Done {
                finish_reason: FinishReason::Stop,
                usage: None,
            },
        ]),
    ]));

    let runner = LocalSubagentRunner::new(
        DelegationConfig::default(),
        AgentConfig::default(),
        transport,
        None,
        None,
    );

    let parent_ctx = ToolContext {
        session_id: "parent-1".to_string(),
        task_id: "root".to_string(),
        platform: "cli".to_string(),
        cwd: PathBuf::from("."),
        cancel_token: CancellationToken::new(),
        is_subagent: false,
        is_background_review: false,
    };

    let wave = vec![
        SubagentTaskRequest {
            goal: "Task 1".to_string(),
            context: None,
            toolsets: None,
            model: None,
            role: None,
            background: false,
            use_worktree: false,
            output_schema: None,
        },
        SubagentTaskRequest {
            goal: "Task 2".to_string(),
            context: None,
            toolsets: None,
            model: None,
            role: None,
            background: false,
            use_worktree: false,
            output_schema: None,
        },
        SubagentTaskRequest {
            goal: "Task 3".to_string(),
            context: None,
            toolsets: None,
            model: None,
            role: None,
            background: false,
            use_worktree: false,
            output_schema: None,
        },
    ];

    let results = runner.run_wave(wave, &parent_ctx).await;
    assert_eq!(results.len(), 3);
    assert!(results.iter().all(|r| r.as_ref().unwrap().completed));
    assert_eq!(runner.ledger_snapshot().len(), 3);

    // Depth limit enforcement
    let deep_runner = LocalSubagentRunner::new(
        DelegationConfig::default(),
        AgentConfig::default(),
        Arc::new(ScriptedTransport::new(vec![])),
        None,
        None,
    )
    .with_depth(1);
    let err = deep_runner
        .delegate_task(
            SubagentTaskRequest {
                goal: "Too deep".to_string(),
                context: None,
                toolsets: None,
                model: None,
                role: None,
                background: false,
                use_worktree: false,
                output_schema: None,
            },
            &parent_ctx,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("depth limit"));

    // Pre-cancelled parent token must abort immediately without calling transport
    let cancelled_token = CancellationToken::new();
    cancelled_token.cancel();
    let cancelled_ctx = ToolContext {
        session_id: "parent-cancelled".to_string(),
        task_id: "root".to_string(),
        platform: "cli".to_string(),
        cwd: PathBuf::from("."),
        cancel_token: cancelled_token,
        is_subagent: false,
        is_background_review: false,
    };
    let unused_transport = Arc::new(ScriptedTransport::new(vec![]));
    let cancel_runner = LocalSubagentRunner::new(
        DelegationConfig::default(),
        AgentConfig::default(),
        unused_transport.clone(),
        None,
        None,
    );
    let cancelled_res = cancel_runner
        .delegate_task(
            SubagentTaskRequest {
                goal: "Should not run".to_string(),
                context: None,
                toolsets: None,
                model: None,
                role: None,
                background: false,
                use_worktree: false,
                output_schema: None,
            },
            &cancelled_ctx,
        )
        .await
        .unwrap();
    assert!(!cancelled_res.completed);
    assert!(
        cancelled_res
            .error
            .as_deref()
            .unwrap_or("")
            .contains("interrupted")
    );
    assert!(unused_transport.seen_requests.lock().is_empty());
}

#[test]
fn test_streaming_scrubber_repair_and_fase4_session_rules() {
    // StreamingThinkScrubber across split deltas & CJK <思考>
    let mut scrubber = StreamingThinkScrubber::new();
    let mut visible = String::new();
    for chunk in [
        "<thi",
        "nk>hidden ",
        "thoughts</th",
        "ink>Hello ",
        "<思考>内部</思考>",
        "world",
    ] {
        visible.push_str(&scrubber.feed(chunk));
    }
    visible.push_str(&scrubber.flush());
    assert_eq!(visible, "Hello world");

    // Malformed tool-call JSON repair
    assert_eq!(repair_tool_call_arguments(""), "{}");
    assert_eq!(repair_tool_call_arguments(r#"{"a": 1,}"#), r#"{"a": 1}"#);
    assert_eq!(
        repair_tool_call_arguments(r#"{"a": "hi""#),
        r#"{"a": "hi"}"#
    );

    // 32-char overlap stitching
    assert_eq!(
        join_truncated_parts(&["abcdef123456".to_string(), "123456xyz".to_string(),]),
        "abcdef123456xyz"
    );

    // Fase 4 session_rules_core
    let cp = json!({"type": "compaction", "encrypted_content": "enc_blob"});
    assert!(is_usable_checkpoint(&cp));
    assert_eq!(without_checkpoints(&[cp]).unwrap().len(), 0);

    let tc = ToolCall {
        id: "call_1".to_string(),
        call_type: "function".to_string(),
        function: ToolCallFunction {
            name: "read_file".to_string(),
            arguments: "{}".to_string(),
        },
        thought_signature: None,
        extra: BTreeMap::new(),
    };
    let uids = mint_tool_call_uids(None, std::slice::from_ref(&tc));
    assert!(uids.contains_key("call_1"));

    let rows = vec![
        Message::user("Check file"),
        Message::assistant_tool_calls(None, vec![tc]),
        Message::tool_result("call_1", "read_file", "ok contents"),
    ];
    let verdict =
        evaluate_safe_continuation(&rows, Some(false), Some(false), Some(false), Some(false));
    assert!(verdict.eligible);
    assert_eq!(verdict.reason, ContinuationReason::Eligible);
    assert_eq!(verdict.completed_tool_call_ids, vec!["call_1"]);
}
