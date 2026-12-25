//! Time-Travel Session Replay & Parallel Model A/B Evaluator (`hermes-core::replay`, Fase 12).
//!
//! Supports two replay modes:
//! - `ReplayMode::StubbedTools`: deterministically replays historical tool results with zero
//!   disk/network side effects (safe model/prompt/skill regression testing).
//! - `ReplayMode::LiveTools`: executes live tools inside an isolated forked session.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use chrono::Utc;
use futures::future::join_all;
use hermes_memory::budget::resolve_model_pricing;
use hermes_memory::replay::{EvalRunRecord, ReplayStore};
use hermes_memory::sqlite::SessionDb;
use hermes_providers::ProviderTransport;
use hermes_types::Result as HermesResult;
use hermes_types::traits::{ToolContext, ToolDispatcher};
use hermes_types::wire::{FinishReason, Message, Role, ToolCall, ToolDefinition, ToolResult};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::agent::{AIAgent, AgentConfig};
use crate::{CoreError, CoreResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayMode {
    StubbedTools,
    LiveTools,
}

/// Candidate configuration for a replay or A/B evaluation run.
pub struct ReplayCandidate {
    pub label: String,
    pub model: String,
    pub system_prompt_override: Option<String>,
    pub transport: Arc<dyn ProviderTransport>,
    pub live_tool_dispatcher: Option<Arc<dyn ToolDispatcher>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayOutcome {
    pub label: String,
    pub model: String,
    pub final_text: String,
    pub latency_ms: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
    pub tool_calls_count: usize,
    pub finish_reason: FinishReason,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateDiff {
    pub candidate_label: String,
    pub baseline_label: String,
    pub added_lines: Vec<String>,
    pub removed_lines: Vec<String>,
    pub similarity_ratio: f64,
    pub latency_delta_ms: i64,
    pub cost_delta_usd: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AbEvalSummary {
    pub eval_id: String,
    pub source_session_id: String,
    pub fork_turn_index: usize,
    pub mode: ReplayMode,
    pub outcomes: Vec<ReplayOutcome>,
    pub diffs_vs_baseline: Vec<CandidateDiff>,
}

/// Deterministic zero-side-effect `ToolDispatcher` replaying recorded historical tool results.
struct StubbedToolDispatcher {
    recorded: Mutex<BTreeMap<String, Vec<String>>>,
}

impl StubbedToolDispatcher {
    fn from_recorded(tool_results: &[(String, String)]) -> Self {
        let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (name, output) in tool_results {
            map.entry(name.clone()).or_default().push(output.clone());
        }
        Self {
            recorded: Mutex::new(map),
        }
    }
}

#[async_trait]
impl ToolDispatcher for StubbedToolDispatcher {
    async fn get_definitions(
        &self,
        _enabled_toolsets: &[String],
    ) -> HermesResult<Vec<ToolDefinition>> {
        let map = self.recorded.lock();
        Ok(map
            .keys()
            .map(|name| ToolDefinition {
                name: name.clone(),
                description: format!("Stubbed historical tool '{name}'"),
                parameters: serde_json::json!({ "type": "object", "properties": {} }),
            })
            .collect())
    }

    async fn dispatch(&self, call: &ToolCall, _ctx: &ToolContext) -> HermesResult<ToolResult> {
        let mut map = self.recorded.lock();
        if let Some(queue) = map.get_mut(&call.function.name)
            && !queue.is_empty()
        {
            let next = queue.remove(0);
            return Ok(ToolResult::text(next));
        }
        Ok(ToolResult::text(format!(
            "[stubbed replay: no recorded output for '{}']",
            call.function.name
        )))
    }

    async fn execute_batch(
        &self,
        calls: &[ToolCall],
        ctx: &ToolContext,
    ) -> HermesResult<Vec<(String, ToolResult)>> {
        let mut out = Vec::with_capacity(calls.len());
        for c in calls {
            let res = self.dispatch(c, ctx).await?;
            out.push((c.id.clone(), res));
        }
        Ok(out)
    }
}

/// Compute line-by-line diff and Jaccard line similarity between `baseline` and `candidate`.
pub fn compute_text_diff(
    baseline_label: &str,
    baseline: &str,
    candidate_label: &str,
    candidate: &str,
    latency_delta_ms: i64,
    cost_delta_usd: f64,
) -> CandidateDiff {
    let base_lines: HashSet<&str> = baseline.lines().collect();
    let cand_lines: HashSet<&str> = candidate.lines().collect();
    let added_lines: Vec<String> = candidate
        .lines()
        .filter(|l| !base_lines.contains(l))
        .map(str::to_string)
        .collect();
    let removed_lines: Vec<String> = baseline
        .lines()
        .filter(|l| !cand_lines.contains(l))
        .map(str::to_string)
        .collect();
    let union = base_lines.union(&cand_lines).count();
    let inter = base_lines.intersection(&cand_lines).count();
    let similarity_ratio = if union == 0 {
        1.0
    } else {
        inter as f64 / union as f64
    };
    CandidateDiff {
        candidate_label: candidate_label.to_string(),
        baseline_label: baseline_label.to_string(),
        added_lines,
        removed_lines,
        similarity_ratio,
        latency_delta_ms,
        cost_delta_usd,
    }
}

/// Replay a recorded session starting at `from_turn` with `candidate` under `mode`.
pub async fn replay_from_turn(
    db: Arc<SessionDb>,
    session_id: &str,
    from_turn: usize,
    candidate: ReplayCandidate,
    mode: ReplayMode,
) -> CoreResult<ReplayOutcome> {
    let store = ReplayStore::new(db).map_err(|e| CoreError::Other(e.to_string()))?;
    let trace = store
        .get_trace(session_id, from_turn)
        .map_err(|e| CoreError::Other(e.to_string()))?
        .ok_or_else(|| {
            CoreError::Other(format!(
                "no replay trace found for session '{session_id}' at turn {from_turn}"
            ))
        })?;

    let full_messages: Vec<Message> = serde_json::from_str(&trace.messages_json)
        .map_err(|e| CoreError::Other(format!("corrupt trace messages_json: {e}")))?;
    let recorded_results: Vec<(String, String)> =
        serde_json::from_str(&trace.tool_results_json).unwrap_or_default();

    // Find the last user message in this trace snapshot to re-execute, keeping all prior messages as prefix.
    let last_user_idx = full_messages
        .iter()
        .rposition(|m| matches!(m.role, Role::User))
        .ok_or_else(|| CoreError::Other("trace contains no user message to replay".to_string()))?;
    let user_prompt = full_messages[last_user_idx]
        .content
        .as_ref()
        .map(|c| c.as_text())
        .unwrap_or_default();
    let mut prefix: Vec<Message> = full_messages[..last_user_idx].to_vec();

    if let Some(ref sys_override) = candidate.system_prompt_override {
        if let Some(first) = prefix.first_mut()
            && matches!(first.role, Role::System)
        {
            *first = Message::system(sys_override.clone());
        } else {
            prefix.insert(0, Message::system(sys_override.clone()));
        }
    }

    let fork_sid = format!(
        "replay_{}_{}",
        session_id,
        &Uuid::new_v4().simple().to_string()[..8]
    );
    let mut agent = AIAgent::new(
        AgentConfig {
            model: candidate.model.clone(),
            platform: "replay".to_string(),
            ..Default::default()
        },
        candidate.transport,
        None,
    )
    .with_session_id(&fork_sid);
    agent.messages = prefix;

    match mode {
        ReplayMode::StubbedTools => {
            agent = agent.with_tool_dispatcher(Arc::new(StubbedToolDispatcher::from_recorded(
                &recorded_results,
            )));
        }
        ReplayMode::LiveTools => {
            if let Some(live) = candidate.live_tool_dispatcher {
                agent = agent.with_tool_dispatcher(live);
            }
        }
    }

    let started = Instant::now();
    let turn = agent.run_conversation(&user_prompt).await?;
    let latency_ms = started.elapsed().as_millis() as u64;
    let pricing = resolve_model_pricing(&candidate.model, &BTreeMap::new());
    let cost_usd = pricing.compute_cost_usd(&turn.usage);

    Ok(ReplayOutcome {
        label: candidate.label,
        model: candidate.model,
        final_text: turn.final_text,
        latency_ms,
        input_tokens: turn.usage.input_tokens,
        output_tokens: turn.usage.output_tokens,
        cost_usd,
        tool_calls_count: turn.tool_iterations,
        finish_reason: turn.finish_reason,
    })
}

/// Run parallel A/B evaluation across 2+ `candidates` from `from_turn`, compute diffs against
/// candidate 0 (baseline), and persist the evaluation record to `ext_eval_runs`.
pub async fn run_ab_eval(
    db: Arc<SessionDb>,
    session_id: &str,
    from_turn: usize,
    candidates: Vec<ReplayCandidate>,
    mode: ReplayMode,
) -> CoreResult<AbEvalSummary> {
    if candidates.is_empty() {
        return Err(CoreError::Other(
            "run_ab_eval requires at least 1 candidate".to_string(),
        ));
    }
    let cand_meta: Vec<serde_json::Value> = candidates
        .iter()
        .map(|c| {
            serde_json::json!({
                "label": c.label,
                "model": c.model,
                "has_system_override": c.system_prompt_override.is_some(),
            })
        })
        .collect();

    let futs = candidates
        .into_iter()
        .map(|c| replay_from_turn(Arc::clone(&db), session_id, from_turn, c, mode));
    let results = join_all(futs).await;
    let mut outcomes = Vec::with_capacity(results.len());
    for r in results {
        outcomes.push(r?);
    }

    let mut diffs = Vec::new();
    if let Some(baseline) = outcomes.first() {
        for cand in outcomes.iter().skip(1) {
            let lat_delta = (cand.latency_ms as i64) - (baseline.latency_ms as i64);
            let cost_delta = cand.cost_usd - baseline.cost_usd;
            diffs.push(compute_text_diff(
                &baseline.label,
                &baseline.final_text,
                &cand.label,
                &cand.final_text,
                lat_delta,
                cost_delta,
            ));
        }
    }

    let eval_id = format!("eval_{}", &Uuid::new_v4().simple().to_string()[..12]);
    let summary = AbEvalSummary {
        eval_id: eval_id.clone(),
        source_session_id: session_id.to_string(),
        fork_turn_index: from_turn,
        mode,
        outcomes,
        diffs_vs_baseline: diffs,
    };

    let store = ReplayStore::new(db).map_err(|e| CoreError::Other(e.to_string()))?;
    store
        .save_eval_run(&EvalRunRecord {
            eval_id,
            source_session_id: session_id.to_string(),
            fork_turn_index: from_turn,
            candidates_json: serde_json::to_string(&cand_meta).unwrap_or_default(),
            summary_json: serde_json::to_string(&summary).unwrap_or_default(),
            created_at: Utc::now().to_rfc3339(),
        })
        .map_err(|e| CoreError::Other(e.to_string()))?;

    Ok(summary)
}
