#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures::stream;
use hermes_core::agent::{AIAgent, AgentConfig};
use hermes_core::replay::{ReplayCandidate, ReplayMode, replay_from_turn, run_ab_eval};
use hermes_memory::replay::ReplayStore;
use hermes_memory::sqlite::SessionDb;
use hermes_providers::{CompletionRequest, ProviderResult, ProviderTransport, TransportStream};
use hermes_types::Result as HermesResult;
use hermes_types::config::DatabaseConfig;
use hermes_types::traits::{ToolContext, ToolDispatcher};
use hermes_types::wire::{
    ApiMode, FinishReason, Role, StreamEvent, TokenUsage, ToolCall, ToolDefinition, ToolResult,
};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

struct ToolCallingMockProvider {
    tag: String,
    usage: TokenUsage,
}

#[async_trait]
impl ProviderTransport for ToolCallingMockProvider {
    fn api_mode(&self) -> ApiMode {
        ApiMode::ChatCompletions
    }

    async fn stream(
        &self,
        request: CompletionRequest,
        _cancel: CancellationToken,
    ) -> ProviderResult<TransportStream> {
        let has_tool_result = request
            .messages
            .iter()
            .any(|m| matches!(m.role, Role::Tool));

        if !has_tool_result {
            let events: Vec<ProviderResult<StreamEvent>> = vec![
                Ok(StreamEvent::ToolCallDelta {
                    index: 0,
                    id: Some("call_1".to_string()),
                    name: Some("fetch_metric".to_string()),
                    arguments_delta: "{\"key\":\"cpu\"}".to_string(),
                    thought_signature: None,
                }),
                Ok(StreamEvent::Done {
                    finish_reason: FinishReason::ToolCalls,
                    usage: Some(self.usage),
                }),
            ];
            return Ok(Box::pin(stream::iter(events)));
        }

        let tool_out = request
            .messages
            .iter()
            .rev()
            .find(|m| matches!(m.role, Role::Tool))
            .and_then(|m| m.content.as_ref())
            .map(|c| c.as_text())
            .unwrap_or_default();

        let reply = format!("[{}] observed: {tool_out}", self.tag);
        let events: Vec<ProviderResult<StreamEvent>> = vec![
            Ok(StreamEvent::TextDelta { text: reply }),
            Ok(StreamEvent::Done {
                finish_reason: FinishReason::Stop,
                usage: Some(self.usage),
            }),
        ];
        Ok(Box::pin(stream::iter(events)))
    }
}

struct CountingLiveToolDispatcher {
    invocations: Arc<AtomicUsize>,
    response: String,
}

#[async_trait]
impl ToolDispatcher for CountingLiveToolDispatcher {
    async fn get_definitions(
        &self,
        _enabled_toolsets: &[String],
    ) -> HermesResult<Vec<ToolDefinition>> {
        Ok(vec![ToolDefinition {
            name: "fetch_metric".to_string(),
            description: "Fetch metric".to_string(),
            parameters: serde_json::json!({ "type": "object" }),
        }])
    }

    async fn dispatch(&self, _call: &ToolCall, _ctx: &ToolContext) -> HermesResult<ToolResult> {
        self.invocations.fetch_add(1, Ordering::SeqCst);
        Ok(ToolResult::text(self.response.clone()))
    }

    async fn execute_batch(
        &self,
        calls: &[ToolCall],
        ctx: &ToolContext,
    ) -> HermesResult<Vec<(String, ToolResult)>> {
        let mut out = Vec::new();
        for c in calls {
            let r = self.dispatch(c, ctx).await?;
            out.push((c.id.clone(), r));
        }
        Ok(out)
    }
}

#[tokio::test]
async fn test_automatic_trace_capture_stubbed_vs_live_replay_and_parallel_ab_eval() {
    let tmp = TempDir::new().unwrap();
    let db =
        Arc::new(SessionDb::open(tmp.path().join("state.db"), &DatabaseConfig::default()).unwrap());
    db.create_session(
        "sess-orig",
        "cli",
        Some("cli"),
        None,
        None,
        Some("model-orig"),
        None,
        None,
    )
    .unwrap();

    let orig_tool_calls = Arc::new(AtomicUsize::new(0));
    let orig_dispatcher: Arc<dyn ToolDispatcher> = Arc::new(CountingLiveToolDispatcher {
        invocations: Arc::clone(&orig_tool_calls),
        response: "cpu=42% (historical)".to_string(),
    });

    // 1. Run original conversation with `record_replay_traces = true`
    let mut agent = AIAgent::new(
        AgentConfig {
            model: "anthropic/claude-sonnet-4".to_string(),
            ..Default::default()
        },
        Arc::new(ToolCallingMockProvider {
            tag: "orig".to_string(),
            usage: TokenUsage {
                input_tokens: 1000,
                output_tokens: 200,
                ..Default::default()
            },
        }),
        None,
    )
    .with_session_id("sess-orig")
    .with_session_db(Arc::clone(&db))
    .with_tool_dispatcher(orig_dispatcher)
    .with_replay_recording(true);

    let orig_out = agent.run_conversation("check cpu usage").await.unwrap();
    assert!(orig_out.final_text.contains("cpu=42% (historical)"));
    assert_eq!(orig_tool_calls.load(Ordering::SeqCst), 1);

    let store = ReplayStore::new(Arc::clone(&db)).unwrap();
    let traces = store.list_traces("sess-orig").unwrap();
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].turn_index, 0);
    assert_eq!(db.schema_version().unwrap(), 35);

    // 2. Replay with `StubbedTools` -> zero live tool invocations, replays historical output!
    let live_counter = Arc::new(AtomicUsize::new(0));
    let live_disp: Arc<dyn ToolDispatcher> = Arc::new(CountingLiveToolDispatcher {
        invocations: Arc::clone(&live_counter),
        response: "cpu=99% (LIVE)".to_string(),
    });
    let stubbed = replay_from_turn(
        Arc::clone(&db),
        "sess-orig",
        0,
        ReplayCandidate {
            label: "stubbed-cand".to_string(),
            model: "gpt-4o-mini".to_string(),
            system_prompt_override: None,
            transport: Arc::new(ToolCallingMockProvider {
                tag: "stub-model".to_string(),
                usage: TokenUsage {
                    input_tokens: 1000,
                    output_tokens: 200,
                    ..Default::default()
                },
            }),
            live_tool_dispatcher: Some(Arc::clone(&live_disp)),
        },
        ReplayMode::StubbedTools,
    )
    .await
    .unwrap();
    assert!(stubbed.final_text.contains("cpu=42% (historical)"));
    assert_eq!(
        live_counter.load(Ordering::SeqCst),
        0,
        "StubbedTools must not invoke live tools"
    );

    // 3. Replay with `LiveTools` -> invokes live tool dispatcher!
    let live = replay_from_turn(
        Arc::clone(&db),
        "sess-orig",
        0,
        ReplayCandidate {
            label: "live-cand".to_string(),
            model: "gpt-4o-mini".to_string(),
            system_prompt_override: None,
            transport: Arc::new(ToolCallingMockProvider {
                tag: "live-model".to_string(),
                usage: TokenUsage {
                    input_tokens: 1000,
                    output_tokens: 200,
                    ..Default::default()
                },
            }),
            live_tool_dispatcher: Some(live_disp),
        },
        ReplayMode::LiveTools,
    )
    .await
    .unwrap();
    assert!(live.final_text.contains("cpu=99% (LIVE)"));
    assert_eq!(live_counter.load(Ordering::SeqCst), 1);

    // 4. Parallel A/B Eval across 2 models persisted into `ext_eval_runs`
    let eval = run_ab_eval(
        Arc::clone(&db),
        "sess-orig",
        0,
        vec![
            ReplayCandidate {
                label: "opus".to_string(),
                model: "anthropic/claude-opus-4.6".to_string(),
                system_prompt_override: None,
                transport: Arc::new(ToolCallingMockProvider {
                    tag: "opus".to_string(),
                    usage: TokenUsage {
                        input_tokens: 10_000,
                        output_tokens: 2_000,
                        ..Default::default()
                    },
                }),
                live_tool_dispatcher: None,
            },
            ReplayCandidate {
                label: "mini".to_string(),
                model: "gpt-4o-mini".to_string(),
                system_prompt_override: Some("Be extra concise.".to_string()),
                transport: Arc::new(ToolCallingMockProvider {
                    tag: "mini".to_string(),
                    usage: TokenUsage {
                        input_tokens: 10_000,
                        output_tokens: 2_000,
                        ..Default::default()
                    },
                }),
                live_tool_dispatcher: None,
            },
        ],
        ReplayMode::StubbedTools,
    )
    .await
    .unwrap();

    assert_eq!(eval.outcomes.len(), 2);
    assert_eq!(eval.diffs_vs_baseline.len(), 1);
    assert!(
        eval.outcomes[0].cost_usd > eval.outcomes[1].cost_usd,
        "opus should cost more than gpt-4o-mini"
    );
    assert!(eval.diffs_vs_baseline[0].cost_delta_usd < 0.0);

    let saved_evals = store.list_eval_runs(Some("sess-orig")).unwrap();
    assert_eq!(saved_evals.len(), 1);
    assert_eq!(saved_evals[0].eval_id, eval.eval_id);
}
