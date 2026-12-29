//! Smart Model Router (`hermes-providers::router`, Fase 10 Extension):
//! - Wraps tiered `ProviderTransport`s (`Fast`, `Balanced`, `Frontier`)
//! - Classifies prompt/context complexity (context length, tool count, architecture/debugging keywords, prior failures)
//! - Automatically escalates on provider error (`Fast -> Balanced -> Frontier`)
//! - Integrates with `BudgetChecker` to downgrade to `Fast`/fallback model on budget warning or limit

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use hermes_types::config::RouterConfig;
use hermes_types::traits::{BudgetChecker, BudgetVerdict, RuntimeTelemetryEvent, TelemetrySink};
use hermes_types::wire::ApiMode;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::{CompletionRequest, ProviderError, ProviderResult, ProviderTransport, TransportStream};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouterTier {
    Fast,
    Balanced,
    Frontier,
}

impl RouterTier {
    pub fn next_higher(self) -> Option<Self> {
        match self {
            Self::Fast => Some(Self::Balanced),
            Self::Balanced => Some(Self::Frontier),
            Self::Frontier => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Balanced => "balanced",
            Self::Frontier => "frontier",
        }
    }
}

const FRONTIER_KEYWORDS: &[&str] = &[
    "architecture",
    "architectural",
    "refactor",
    "deadlock",
    "race condition",
    "security audit",
    "vulnerability",
    "cryptography",
    "migration plan",
    "distributed consensus",
    "stack trace",
    "memory leak",
    "root cause",
    "formal proof",
    "optimize algorithm",
    "system design",
];

const BALANCED_KEYWORDS: &[&str] = &[
    "implement",
    "debug",
    "fix bug",
    "write tests",
    "integration test",
    "sql schema",
    "dockerfile",
    "regex",
    "parse",
    "analyze",
];

/// Classify a `CompletionRequest` into `(RouterTier, reason)` based on
/// context size, tool surface, complexity keywords, and prior failure count.
pub fn classify_complexity_with_reason(
    request: &CompletionRequest,
    prior_failures: usize,
    cfg: &RouterConfig,
) -> (RouterTier, &'static str) {
    let mut total_chars = 0usize;
    let mut tool_turns = 0usize;
    let mut last_user_lower = String::new();

    for msg in &request.messages {
        let text = msg
            .content
            .as_ref()
            .map(|c| c.as_text())
            .unwrap_or_default();
        total_chars += text.len();
        if matches!(msg.role, hermes_types::wire::Role::Tool) {
            tool_turns += 1;
        }
        if matches!(msg.role, hermes_types::wire::Role::User) {
            last_user_lower = text.to_ascii_lowercase();
        }
    }

    // Repeated failures or huge context immediately select Frontier.
    if prior_failures >= cfg.escalate_after_tool_failures {
        return (RouterTier::Frontier, "tool_failures");
    }
    if total_chars >= cfg.frontier_context_chars {
        return (RouterTier::Frontier, "context_length");
    }
    if FRONTIER_KEYWORDS
        .iter()
        .any(|kw| last_user_lower.contains(kw))
    {
        return (RouterTier::Frontier, "frontier_keyword");
    }

    if prior_failures > 0 {
        return (RouterTier::Balanced, "prior_failure");
    }
    if tool_turns >= 4 {
        return (RouterTier::Balanced, "multi_tool_turns");
    }
    if total_chars >= cfg.frontier_context_chars / 3 {
        return (RouterTier::Balanced, "medium_context");
    }
    if BALANCED_KEYWORDS
        .iter()
        .any(|kw| last_user_lower.contains(kw))
    {
        return (RouterTier::Balanced, "balanced_keyword");
    }

    (RouterTier::Fast, "lightweight_prompt")
}

/// Classify a `CompletionRequest` into `Fast`, `Balanced`, or `Frontier` based on
/// context size, tool surface, complexity keywords, and prior failure count.
pub fn classify_complexity(
    request: &CompletionRequest,
    prior_failures: usize,
    cfg: &RouterConfig,
) -> RouterTier {
    classify_complexity_with_reason(request, prior_failures, cfg).0
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RoutingStats {
    pub fast_calls: usize,
    pub balanced_calls: usize,
    pub frontier_calls: usize,
    pub escalations: usize,
    pub budget_downgrades: usize,
    pub last_routed_model: Option<String>,
    pub last_routed_tier: Option<RouterTier>,
}

struct TierSlot {
    model: String,
    transport: Arc<dyn ProviderTransport>,
}

/// Tiered `ProviderTransport` router with complexity classification, error escalation,
/// and `BudgetChecker` integration.
pub struct ModelRouter {
    pub config: RouterConfig,
    profile: String,
    tiers: BTreeMap<RouterTier, TierSlot>,
    budget: Option<Arc<dyn BudgetChecker>>,
    telemetry: Option<Arc<dyn TelemetrySink>>,
    consecutive_tool_failures: AtomicUsize,
    stats: Mutex<RoutingStats>,
}

impl ModelRouter {
    pub fn new(config: RouterConfig, profile: impl Into<String>) -> Self {
        Self {
            config,
            profile: profile.into(),
            tiers: BTreeMap::new(),
            budget: None,
            telemetry: None,
            consecutive_tool_failures: AtomicUsize::new(0),
            stats: Mutex::new(RoutingStats::default()),
        }
    }

    pub fn with_tier(
        mut self,
        tier: RouterTier,
        model: impl Into<String>,
        transport: Arc<dyn ProviderTransport>,
    ) -> Self {
        self.tiers.insert(
            tier,
            TierSlot {
                model: model.into(),
                transport,
            },
        );
        self
    }

    pub fn with_budget(mut self, budget: Arc<dyn BudgetChecker>) -> Self {
        self.budget = Some(budget);
        self
    }

    pub fn with_telemetry(mut self, sink: Arc<dyn TelemetrySink>) -> Self {
        self.telemetry = Some(sink);
        self
    }

    fn emit_decision(&self, session_id: Option<&str>, tier: RouterTier, model: &str, reason: &str) {
        if let Some(ref sink) = self.telemetry {
            sink.emit(RuntimeTelemetryEvent {
                kind: "router.decision".to_string(),
                session_id: session_id.map(str::to_string),
                detail: format!("tier={tier:?} model={model} reason={reason}"),
                latency_ms: None,
                cost_usd: None,
            });
        }
    }

    pub fn record_tool_failure(&self) {
        self.consecutive_tool_failures
            .fetch_add(1, Ordering::SeqCst);
    }

    pub fn reset_tool_failures(&self) {
        self.consecutive_tool_failures.store(0, Ordering::SeqCst);
    }

    pub fn stats(&self) -> RoutingStats {
        self.stats.lock().clone()
    }

    fn resolve_tier_slot(&self, desired: RouterTier) -> Option<(RouterTier, &TierSlot)> {
        if let Some(slot) = self.tiers.get(&desired) {
            return Some((desired, slot));
        }
        // Fallback order: Balanced -> Frontier -> Fast
        for fallback in [RouterTier::Balanced, RouterTier::Frontier, RouterTier::Fast] {
            if let Some(slot) = self.tiers.get(&fallback) {
                return Some((fallback, slot));
            }
        }
        None
    }

    fn record_tier_hit(&self, tier: RouterTier, model: &str) {
        let mut st = self.stats.lock();
        match tier {
            RouterTier::Fast => st.fast_calls += 1,
            RouterTier::Balanced => st.balanced_calls += 1,
            RouterTier::Frontier => st.frontier_calls += 1,
        }
        st.last_routed_tier = Some(tier);
        st.last_routed_model = Some(model.to_string());
    }
}

#[async_trait]
impl ProviderTransport for ModelRouter {
    fn api_mode(&self) -> ApiMode {
        self.tiers
            .values()
            .next()
            .map(|s| s.transport.api_mode())
            .unwrap_or(ApiMode::ChatCompletions)
    }

    async fn stream(
        &self,
        request: CompletionRequest,
        cancel: CancellationToken,
    ) -> ProviderResult<TransportStream> {
        let failures = self.consecutive_tool_failures.load(Ordering::SeqCst);
        let (mut desired_tier, mut reason) =
            classify_complexity_with_reason(&request, failures, &self.config);
        let mut forced_model: Option<String> = None;

        // Consult BudgetChecker if attached.
        if let Some(ref budget) = self.budget {
            let sid = request.session_id.as_deref().unwrap_or("default");
            let candidate_model = self
                .resolve_tier_slot(desired_tier)
                .map(|(_, s)| s.model.as_str())
                .unwrap_or(request.model.as_str());
            match budget.check_budget(sid, &self.profile, candidate_model) {
                BudgetVerdict::HardStop { reason } => {
                    return Err(ProviderError::Config(format!("budget hard stop: {reason}")));
                }
                BudgetVerdict::DowngradeToModel { fallback_model, .. } => {
                    desired_tier = RouterTier::Fast;
                    forced_model = Some(fallback_model);
                    reason = "budget_downgrade";
                    self.stats.lock().budget_downgrades += 1;
                }
                BudgetVerdict::Allow {
                    warning: Some(_), ..
                } => {
                    if desired_tier != RouterTier::Fast {
                        desired_tier = RouterTier::Fast;
                        reason = "budget_warning_downgrade";
                        self.stats.lock().budget_downgrades += 1;
                    }
                }
                BudgetVerdict::Allow { warning: None, .. } => {}
            }
        }

        let Some((mut active_tier, mut slot)) = self.resolve_tier_slot(desired_tier) else {
            return Err(ProviderError::Config(
                "ModelRouter has no configured tiers".to_string(),
            ));
        };

        loop {
            let mut tier_req = request.clone();
            tier_req.model = forced_model.clone().unwrap_or_else(|| slot.model.clone());
            self.record_tier_hit(active_tier, &tier_req.model);
            self.emit_decision(
                request.session_id.as_deref(),
                active_tier,
                &tier_req.model,
                reason,
            );

            match slot.transport.stream(tier_req, cancel.clone()).await {
                Ok(stream) => return Ok(stream),
                Err(err) => {
                    if !self.config.escalate_on_error || forced_model.is_some() {
                        return Err(err);
                    }
                    // Escalate to the next higher configured tier.
                    let mut next = active_tier.next_higher();
                    let mut escalated_slot = None;
                    while let Some(candidate) = next {
                        if let Some(s) = self.tiers.get(&candidate) {
                            escalated_slot = Some((candidate, s));
                            break;
                        }
                        next = candidate.next_higher();
                    }
                    if let Some((new_tier, new_slot)) = escalated_slot {
                        self.stats.lock().escalations += 1;
                        active_tier = new_tier;
                        slot = new_slot;
                        reason = "error_escalation";
                        continue;
                    }
                    return Err(err);
                }
            }
        }
    }
}
