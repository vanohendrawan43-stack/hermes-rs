#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use clap::Parser;
use futures::stream;
use hermes_batch::compressor::{
    CompressCliArgs, CompressionConfig, compress_jsonl_file, compress_trajectory, snap_boundary,
};
use hermes_batch::distributions::{
    ALL_DISTRIBUTIONS, sample_toolsets_from_distribution, validate_distribution,
};
use hermes_batch::runner::{
    BatchAgentFactory, BatchCliArgs, BatchRunner, BatchRunnerConfig, ShareGptTurn,
};
use hermes_core::agent::{AIAgent, AgentConfig};
use hermes_providers::{CompletionRequest, ProviderResult, ProviderTransport, TransportStream};
use hermes_types::Result as HermesResult;
use hermes_types::traits::{AuxiliaryLlm, AuxiliaryLlmRequest};
use hermes_types::wire::{ApiMode, FinishReason, Message, ReasoningEffort, Role, StreamEvent};
use rand::SeedableRng;
use rand::rngs::StdRng;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

struct MockBatchProvider {
    calls: Arc<AtomicUsize>,
    emit_reasoning: bool,
}

#[async_trait]
impl ProviderTransport for MockBatchProvider {
    fn api_mode(&self) -> ApiMode {
        ApiMode::ChatCompletions
    }

    async fn stream(
        &self,
        request: CompletionRequest,
        _cancel: CancellationToken,
    ) -> ProviderResult<TransportStream> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let last_user = request
            .messages
            .iter()
            .rev()
            .find(|m| matches!(m.role, Role::User))
            .and_then(|m| m.content.as_ref())
            .map(|c| c.as_text())
            .unwrap_or_default();

        let mut events: Vec<ProviderResult<StreamEvent>> = Vec::new();
        if self.emit_reasoning {
            events.push(Ok(StreamEvent::ReasoningDelta {
                text: "analyzing prompt".to_string(),
            }));
        }
        events.push(Ok(StreamEvent::TextDelta {
            text: format!(
                "Batch answer for: {last_user} (leak test sk-proj-abcdefghijklmnopqrstuvwxyz123456)"
            ),
        }));
        events.push(Ok(StreamEvent::Done {
            finish_reason: FinishReason::Stop,
            usage: None,
        }));
        Ok(Box::pin(stream::iter(events)))
    }
}

struct MockAuxSummarizer;

#[async_trait]
impl AuxiliaryLlm for MockAuxSummarizer {
    async fn call_llm(&self, _request: AuxiliaryLlmRequest) -> HermesResult<Message> {
        Ok(Message::assistant(
            "[CONTEXT SUMMARY]: Assistant ran search and inspected files successfully.",
        ))
    }
}

#[test]
fn test_all_17_toolset_distributions_and_compound_cooccurrence() {
    assert_eq!(ALL_DISTRIBUTIONS.len(), 17);
    for d in ALL_DISTRIBUTIONS {
        assert!(validate_distribution(d.name));
    }
    assert!(!validate_distribution("nonexistent_dist"));

    // Verify deterministic seeded RNG and `+`-grouped compound `browser+search` co-occurrence
    let mut rng1 = StdRng::seed_from_u64(12345);
    let mut rng2 = StdRng::seed_from_u64(12345);
    for _ in 0..50 {
        let s1 = sample_toolsets_from_distribution("browser_tasks", &mut rng1).unwrap();
        let s2 = sample_toolsets_from_distribution("browser_tasks", &mut rng2).unwrap();
        assert_eq!(s1, s2, "seeded sampling must be deterministic");
        assert!(!s1.is_empty(), "must never return empty toolset list");
        let has_browser = s1.iter().any(|t| t == "browser");
        let has_search = s1.iter().any(|t| t == "search");
        assert_eq!(
            has_browser, has_search,
            "browser+search compound must always co-occur atomically"
        );
    }
}

#[tokio::test]
async fn test_batch_runner_parallel_fsync_resume_tombstones_redaction_and_stats() {
    let tmp = tempfile::tempdir().unwrap();
    let ds_path = tmp.path().join("prompts.jsonl");
    std::fs::write(
        &ds_path,
        concat!(
            "{\"prompt\": \"First task\"}\n",
            "{\"prompt\": \"Second task\"}\n",
            "{\"prompt\": \"Third task\"}\n",
        ),
    )
    .unwrap();

    // 1. Normal parallel run with reasoning enabled -> all 3 succeed, secrets redacted in trajectories.jsonl
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_cl = Arc::clone(&calls);
    let factory: BatchAgentFactory = Arc::new(move |sid, toolsets, cfg| {
        let agent_cfg = AgentConfig {
            model: cfg.model.clone(),
            platform: "batch".to_string(),
            enabled_toolsets: toolsets.to_vec(),
            reasoning_effort: cfg.reasoning_effort,
            ..Default::default()
        };
        Ok(AIAgent::new(
            agent_cfg,
            Arc::new(MockBatchProvider {
                calls: Arc::clone(&calls_cl),
                emit_reasoning: true,
            }) as Arc<dyn ProviderTransport>,
            None,
        )
        .with_session_id(sid))
    });

    let cfg = BatchRunnerConfig {
        dataset_file: ds_path.clone(),
        output_root: tmp.path().join("runs"),
        run_name: "run_alpha".to_string(),
        batch_size: 2,
        distribution: "browser_tasks".to_string(),
        num_workers: 2,
        max_turns: 10,
        model: "test-model".to_string(),
        base_url: None,
        api_key: None,
        reasoning_effort: Some(ReasoningEffort::Medium),
        reasoning_disabled: false,
        providers_allowed: Vec::new(),
        providers_ignored: Vec::new(),
        providers_order: Vec::new(),
        provider_sort: None,
        max_samples: None,
        seed: 7,
    };

    let runner = BatchRunner::new(cfg.clone(), factory).unwrap();
    let stats = runner.run(false).await.unwrap();
    assert_eq!(stats.total_samples, 3);
    assert_eq!(stats.completed_samples, 3);
    assert_eq!(stats.zero_reasoning_tombstones, 0);
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    let run_dir = runner.run_dir();
    assert!(run_dir.join("batch_0.jsonl").exists());
    assert!(run_dir.join("batch_1.jsonl").exists());
    assert!(run_dir.join("checkpoint.json").exists());
    assert!(run_dir.join("statistics.json").exists());

    // Verify ShareGPT `trajectories.jsonl` redacted the leaked `sk-proj-...` key!
    let traj_raw = std::fs::read_to_string(run_dir.join("trajectories.jsonl")).unwrap();
    assert_eq!(traj_raw.lines().count(), 3);
    assert!(
        !traj_raw.contains("sk-proj-abcdefghijklmnopqrstuvwxyz123456"),
        "ShareGPT export must redact secrets"
    );

    // 2. `--resume` skips all 3 already-completed samples -> 0 additional LLM calls!
    let stats_resumed = runner.run(true).await.unwrap();
    assert_eq!(stats_resumed.completed_samples, 3);
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    // 3. Zero-reasoning tombstone test: reasoning expected, but provider emits 0 reasoning turns
    let tomb_calls = Arc::new(AtomicUsize::new(0));
    let tomb_factory: BatchAgentFactory = Arc::new(move |sid, toolsets, cfg| {
        let agent_cfg = AgentConfig {
            model: cfg.model.clone(),
            platform: "batch".to_string(),
            enabled_toolsets: toolsets.to_vec(),
            reasoning_effort: cfg.reasoning_effort,
            ..Default::default()
        };
        Ok(AIAgent::new(
            agent_cfg,
            Arc::new(MockBatchProvider {
                calls: Arc::clone(&tomb_calls),
                emit_reasoning: false,
            }) as Arc<dyn ProviderTransport>,
            None,
        )
        .with_session_id(sid))
    });
    let mut tomb_cfg = cfg;
    tomb_cfg.run_name = "run_tombstone".to_string();
    let tomb_runner = BatchRunner::new(tomb_cfg, tomb_factory).unwrap();
    let tomb_stats = tomb_runner.run(false).await.unwrap();
    assert_eq!(tomb_stats.zero_reasoning_tombstones, 3);
    assert_eq!(tomb_stats.completed_samples, 0);
}

#[tokio::test]
async fn test_trajectory_compressor_boundary_snapping_metrics_and_cli_flags() {
    // 1. Verify exact CLI flag parsing parity
    let b_args = BatchCliArgs::parse_from([
        "hermes-batch",
        "--dataset_file",
        "prompts.jsonl",
        "--batch_size",
        "10",
        "--run_name",
        "demo",
        "--distribution",
        "browser_tasks",
        "--resume",
        "--num_workers",
        "4",
        "--reasoning_effort",
        "high",
    ]);
    assert_eq!(b_args.distribution, "browser_tasks");
    assert!(b_args.resume);

    let c_args = CompressCliArgs::parse_from([
        "hermes-compress",
        "--input",
        "trajectories.jsonl",
        "--target_max_tokens",
        "8000",
        "--protect_last_n_turns",
        "4",
        "--max_concurrent_requests",
        "8",
    ]);
    assert_eq!(c_args.target_max_tokens, 8000);
    assert_eq!(c_args.max_concurrent_requests, 8);

    // 2. Hard ShareGPT boundary snapping invariant: never land on a `"tool"` turn!
    let turns = vec![
        ShareGptTurn {
            from: "system".into(),
            value: "You are Hermes.".into(),
        },
        ShareGptTurn {
            from: "human".into(),
            value: "Inspect project files.".into(),
        },
        ShareGptTurn {
            from: "gpt".into(),
            value: "<tool_call>{\"name\":\"read_file\"}</tool_call>".into(),
        },
        ShareGptTurn {
            from: "tool".into(),
            value: format!("<tool_response>{}</tool_response>", "A".repeat(800)),
        },
        ShareGptTurn {
            from: "gpt".into(),
            value: "<tool_call>{\"name\":\"search_files\"}</tool_call>".into(),
        },
        ShareGptTurn {
            from: "tool".into(),
            value: format!("<tool_response>{}</tool_response>", "B".repeat(800)),
        },
        ShareGptTurn {
            from: "gpt".into(),
            value: "<tool_call>{\"name\":\"terminal\"}</tool_call>".into(),
        },
        ShareGptTurn {
            from: "tool".into(),
            value: format!("<tool_response>{}</tool_response>", "C".repeat(800)),
        },
        ShareGptTurn {
            from: "gpt".into(),
            value: "Done with middle steps.".into(),
        },
        ShareGptTurn {
            from: "human".into(),
            value: "Thanks!".into(),
        },
        ShareGptTurn {
            from: "gpt".into(),
            value: "You're welcome!".into(),
        },
    ];

    // Snapping onto index 5 (which is a `"tool"` turn) must move forward to index 6 (`"gpt"`)!
    assert_eq!(snap_boundary(&turns, 5, 0, turns.len()), 6);

    let cfg = CompressionConfig {
        target_max_tokens: 150,
        summary_target_tokens: 50,
        protect_last_n_turns: 2,
        max_concurrent_requests: 4,
        ..Default::default()
    };
    let llm: Arc<dyn AuxiliaryLlm> = Arc::new(MockAuxSummarizer);
    let (compressed, metrics) = compress_trajectory(&turns, &cfg, Some(&llm)).await;
    assert!(metrics.was_compressed);
    assert!(metrics.tokens_saved > 0);
    // Verify NO orphaned `"tool"` turn follows a `"human"` summary turn!
    for win in compressed.windows(2) {
        if win[1].from == "tool" {
            assert_eq!(
                win[0].from, "gpt",
                "tool turn must always remain paired with preceding gpt turn"
            );
        }
    }

    // 3. Full JSONL file compression + `compression_metrics.json`
    let tmp = tempfile::tempdir().unwrap();
    let in_path = tmp.path().join("trajectories.jsonl");
    let out_path = tmp.path().join("trajectories_compressed.jsonl");
    let row = json!({ "sample_index": 0, "conversations": turns });
    std::fs::write(&in_path, format!("{row}\n")).unwrap();

    let agg = compress_jsonl_file(&in_path, &out_path, &cfg, Some(llm))
        .await
        .unwrap();
    assert_eq!(agg.total_trajectories, 1);
    assert_eq!(agg.compressed_count, 1);
    assert!(tmp.path().join("compression_metrics.json").exists());
    let metrics_val: Value = serde_json::from_str(
        &std::fs::read_to_string(tmp.path().join("compression_metrics.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(metrics_val["compressed_count"], 1);
}
