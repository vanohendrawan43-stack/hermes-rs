#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures::stream;
use hermes_core::CoreError;
use hermes_core::agent::{AIAgent, AgentConfig};
use hermes_memory::budget::{BudgetGuard, resolve_model_pricing};
use hermes_memory::sqlite::SessionDb;
use hermes_providers::router::{ModelRouter, RouterTier, classify_complexity};
use hermes_providers::{
    CompletionRequest, ProviderError, ProviderResult, ProviderTransport, TransportStream,
};
use hermes_types::config::{
    BudgetConfig, BudgetExceededAction, DatabaseConfig, HermesConfig, RouterConfig,
};
use hermes_types::traits::{BudgetChecker, BudgetVerdict};
use hermes_types::wire::{ApiMode, FinishReason, Message, StreamEvent, TokenUsage};
use parking_lot::Mutex;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

struct RecordingProvider {
    label: String,
    fail_with_http_500: bool,
    seen_models: Arc<Mutex<Vec<String>>>,
    calls: Arc<AtomicUsize>,
    usage_per_call: TokenUsage,
}

#[async_trait]
impl ProviderTransport for RecordingProvider {
    fn api_mode(&self) -> ApiMode {
        ApiMode::ChatCompletions
    }

    async fn stream(
        &self,
        request: CompletionRequest,
        _cancel: CancellationToken,
    ) -> ProviderResult<TransportStream> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen_models.lock().push(request.model.clone());
        if self.fail_with_http_500 {
            return Err(ProviderError::Http {
                status: 500,
                message: format!("{} tier simulated outage", self.label),
                retryable: true,
            });
        }
        let reply = format!("served by {} ({})", self.label, request.model);
        let events: Vec<ProviderResult<StreamEvent>> = vec![
            Ok(StreamEvent::TextDelta { text: reply }),
            Ok(StreamEvent::Done {
                finish_reason: FinishReason::Stop,
                usage: Some(self.usage_per_call),
            }),
        ];
        Ok(Box::pin(stream::iter(events)))
    }
}

#[test]
fn test_pricing_cache_tokens_and_v35_schema_compatibility() {
    // 1. Built-in Claude Opus pricing (15 / 75 / 1.5 / 18.75 per 1M)
    let custom = BTreeMap::new();
    let opus = resolve_model_pricing("anthropic/claude-opus-4.6", &custom);
    let usage = TokenUsage {
        input_tokens: 1_000_000,
        output_tokens: 100_000,
        cache_read_tokens: 1_000_000,
        cache_write_tokens: 100_000,
        reasoning_tokens: 100_000,
    };
    let cost = opus.compute_cost_usd(&usage);
    // 15.0 + (0.2M * 75.0 = 15.0) + 1.5 + 1.875 = 33.375
    assert!((cost - 33.375).abs() < 1e-6, "unexpected opus cost: {cost}");

    // Local / free models cost $0.0
    let local = resolve_model_pricing("ollama/qwen2.5-coder:32b", &custom);
    assert_eq!(local.compute_cost_usd(&usage), 0.0);

    // Custom pricing override wins
    let mut overrides = BTreeMap::new();
    overrides.insert("my-custom-model".to_string(), [2.0, 4.0, 0.5, 1.0]);
    let cm = resolve_model_pricing("my-custom-model", &overrides);
    assert_eq!(cm.input_per_million, 2.0);

    // 2. Verify ExtensionsConfig default omits `extensions:` in YAML (v1.0.6 parity)
    let tmp = TempDir::new().unwrap();
    let cfg = HermesConfig::default();
    let cfg_path = tmp.path().join("config.yaml");
    cfg.save_to_path(&cfg_path).unwrap();
    let yaml = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(
        !yaml.contains("extensions:"),
        "default ExtensionsConfig must be omitted from config.yaml"
    );

    // 3. Verify `ext_budget_ledger` coexists cleanly with `state.db` v35
    let db =
        Arc::new(SessionDb::open(tmp.path().join("state.db"), &DatabaseConfig::default()).unwrap());
    assert_eq!(db.schema_version().unwrap(), 35);
    let guard = BudgetGuard::new(Arc::clone(&db), BudgetConfig::default()).unwrap();
    let recorded = guard
        .record_usage("sess-1", "default", "anthropic/claude-sonnet-4", &usage)
        .unwrap();
    assert!(recorded > 0.0);
    assert_eq!(guard.list_recent(10).unwrap().len(), 1);
    assert_eq!(db.schema_version().unwrap(), 35);
}

#[tokio::test]
async fn test_budget_guard_hard_stop_and_downgrade_in_agent_loop() {
    let tmp = TempDir::new().unwrap();
    let db =
        Arc::new(SessionDb::open(tmp.path().join("state.db"), &DatabaseConfig::default()).unwrap());

    let heavy_usage = TokenUsage {
        input_tokens: 100_000,
        output_tokens: 50_000,
        ..Default::default()
    };

    // --- 1. HardStop when per_session_limit_usd is exceeded ---
    let stop_cfg = BudgetConfig {
        enabled: true,
        per_session_limit_usd: Some(0.50),
        on_exceeded: BudgetExceededAction::HardStop,
        ..Default::default()
    };
    let stop_guard = Arc::new(BudgetGuard::new(Arc::clone(&db), stop_cfg).unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let calls = Arc::new(AtomicUsize::new(0));
    let provider: Arc<dyn ProviderTransport> = Arc::new(RecordingProvider {
        label: "primary".to_string(),
        fail_with_http_500: false,
        seen_models: Arc::clone(&seen),
        calls: Arc::clone(&calls),
        usage_per_call: heavy_usage,
    });

    let mut agent = AIAgent::new(
        AgentConfig {
            model: "anthropic/claude-opus-4.6".to_string(),
            ..Default::default()
        },
        Arc::clone(&provider),
        None,
    )
    .with_session_id("sess-hardstop")
    .with_budget_guard(Arc::clone(&stop_guard) as Arc<dyn BudgetChecker>);

    // Turn 1 succeeds and records ~$5.25 (> $0.50 limit)
    let out1 = agent.run_conversation("hello").await.unwrap();
    assert!(out1.final_text.contains("claude-opus-4.6"));

    // Turn 2 must be blocked with CoreError::BudgetExceeded!
    let err = agent.run_conversation("second turn").await.unwrap_err();
    assert!(
        matches!(err, CoreError::BudgetExceeded(_)),
        "expected BudgetExceeded, got: {err:?}"
    );

    // --- 2. DowngradeToModel switches model automatically when limit exceeded ---
    let dg_cfg = BudgetConfig {
        enabled: true,
        per_session_limit_usd: Some(0.50),
        on_exceeded: BudgetExceededAction::DowngradeToModel {
            fallback_model: "ollama/qwen2.5-coder:7b".to_string(),
        },
        ..Default::default()
    };
    let dg_guard = Arc::new(BudgetGuard::new(Arc::clone(&db), dg_cfg).unwrap());
    let mut dg_agent = AIAgent::new(
        AgentConfig {
            model: "anthropic/claude-opus-4.6".to_string(),
            ..Default::default()
        },
        provider,
        None,
    )
    .with_session_id("sess-downgrade")
    .with_budget_guard(dg_guard as Arc<dyn BudgetChecker>);

    dg_agent.run_conversation("turn 1").await.unwrap();
    let out2 = dg_agent.run_conversation("turn 2").await.unwrap();
    assert!(
        out2.final_text.contains("ollama/qwen2.5-coder:7b"),
        "expected automatic downgrade to fallback model, got: {}",
        out2.final_text
    );
}

#[tokio::test]
async fn test_smart_model_router_complexity_escalation_and_budget_downgrade() {
    let r_cfg = RouterConfig {
        enabled: true,
        escalate_on_error: true,
        escalate_after_tool_failures: 2,
        frontier_context_chars: 20_000,
        ..Default::default()
    };

    // 1. Complexity classification: Fast vs Balanced vs Frontier
    let simple_req = CompletionRequest::new("auto", vec![Message::user("What is 2 + 2?")]);
    assert_eq!(
        classify_complexity(&simple_req, 0, &r_cfg),
        RouterTier::Fast
    );

    let debug_req = CompletionRequest::new(
        "auto",
        vec![Message::user(
            "Please debug and write tests for this parser",
        )],
    );
    assert_eq!(
        classify_complexity(&debug_req, 0, &r_cfg),
        RouterTier::Balanced
    );

    let arch_req = CompletionRequest::new(
        "auto",
        vec![Message::user(
            "Design the distributed consensus architecture and security audit",
        )],
    );
    assert_eq!(
        classify_complexity(&arch_req, 0, &r_cfg),
        RouterTier::Frontier
    );

    // Repeated failures escalate even a simple prompt to Frontier!
    assert_eq!(
        classify_complexity(&simple_req, 2, &r_cfg),
        RouterTier::Frontier
    );

    // 2. Automatic escalation when Fast tier returns HTTP 500 -> escalates to Balanced!
    let fast_seen = Arc::new(Mutex::new(Vec::new()));
    let bal_seen = Arc::new(Mutex::new(Vec::new()));
    let front_seen = Arc::new(Mutex::new(Vec::new()));

    let router = ModelRouter::new(r_cfg.clone(), "default")
        .with_tier(
            RouterTier::Fast,
            "gpt-4o-mini",
            Arc::new(RecordingProvider {
                label: "fast".to_string(),
                fail_with_http_500: true, // fails -> triggers escalation!
                seen_models: Arc::clone(&fast_seen),
                calls: Arc::new(AtomicUsize::new(0)),
                usage_per_call: TokenUsage::default(),
            }),
        )
        .with_tier(
            RouterTier::Balanced,
            "anthropic/claude-sonnet-4",
            Arc::new(RecordingProvider {
                label: "balanced".to_string(),
                fail_with_http_500: false,
                seen_models: Arc::clone(&bal_seen),
                calls: Arc::new(AtomicUsize::new(0)),
                usage_per_call: TokenUsage::default(),
            }),
        )
        .with_tier(
            RouterTier::Frontier,
            "anthropic/claude-opus-4.6",
            Arc::new(RecordingProvider {
                label: "frontier".to_string(),
                fail_with_http_500: false,
                seen_models: Arc::clone(&front_seen),
                calls: Arc::new(AtomicUsize::new(0)),
                usage_per_call: TokenUsage::default(),
            }),
        );

    let resp = router
        .complete(simple_req.clone(), CancellationToken::new())
        .await
        .unwrap();
    assert!(resp.message.content.unwrap().as_text().contains("balanced"));
    assert_eq!(router.stats().escalations, 1);

    // Frontier prompt routes directly to Frontier tier!
    let f_resp = router
        .complete(arch_req.clone(), CancellationToken::new())
        .await
        .unwrap();
    assert!(
        f_resp
            .message
            .content
            .unwrap()
            .as_text()
            .contains("frontier")
    );

    // 3. Budget warning proactively downgrades Frontier prompt to Fast tier!
    let tmp = TempDir::new().unwrap();
    let db =
        Arc::new(SessionDb::open(tmp.path().join("state.db"), &DatabaseConfig::default()).unwrap());
    let warn_guard = Arc::new(
        BudgetGuard::new(
            db,
            BudgetConfig {
                enabled: true,
                daily_limit_usd: Some(1.0),
                warning_threshold_ratio: 0.5,
                on_exceeded: BudgetExceededAction::DowngradeToModel {
                    fallback_model: "ollama/llama3".to_string(),
                },
                ..Default::default()
            },
        )
        .unwrap(),
    );
    // Spend $0.75 (75% of $1.00 daily limit -> triggers warning downgrade)
    warn_guard
        .record_usage(
            "s-warn",
            "default",
            "anthropic/claude-opus-4.6",
            &TokenUsage {
                input_tokens: 50_000,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(matches!(
        warn_guard.check_budget("s-warn", "default", "anthropic/claude-opus-4.6"),
        BudgetVerdict::Allow {
            warning: Some(_),
            ..
        }
    ));

    let budgeted_router = ModelRouter::new(r_cfg, "default")
        .with_budget(warn_guard as Arc<dyn BudgetChecker>)
        .with_tier(
            RouterTier::Fast,
            "gpt-4o-mini",
            Arc::new(RecordingProvider {
                label: "fast-ok".to_string(),
                fail_with_http_500: false,
                seen_models: Arc::new(Mutex::new(Vec::new())),
                calls: Arc::new(AtomicUsize::new(0)),
                usage_per_call: TokenUsage::default(),
            }),
        )
        .with_tier(
            RouterTier::Frontier,
            "anthropic/claude-opus-4.6",
            Arc::new(RecordingProvider {
                label: "frontier".to_string(),
                fail_with_http_500: false,
                seen_models: Arc::new(Mutex::new(Vec::new())),
                calls: Arc::new(AtomicUsize::new(0)),
                usage_per_call: TokenUsage::default(),
            }),
        );

    let mut req_with_sid = arch_req;
    req_with_sid.session_id = Some("s-warn".to_string());
    let b_resp = budgeted_router
        .complete(req_with_sid, CancellationToken::new())
        .await
        .unwrap();
    assert!(
        b_resp
            .message
            .content
            .unwrap()
            .as_text()
            .contains("fast-ok")
    );
    assert_eq!(budgeted_router.stats().budget_downgrades, 1);
}
