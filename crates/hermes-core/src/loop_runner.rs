//! Core `run_conversation` runtime loop mirrored 1:1 from
//! `agent/conversation_loop.py` and `agent/turn_*.py`.
//!
//! Invariants enforced:
//! - Acquires durable cross-process turn lease on `SessionDb`
//! - Enforces `IterationBudget` and `run_budget_seconds`
//! - Runs preflight context gate (`ContextEngine::should_compress`) under `CompressionCommitFence`
//! - Inner API retry/failover loop (429 backoff, 401 failover, context overflow -> compaction + retry)
//! - `redirect` aborts only the active HTTP request token and drains steers into next attempt
//! - **Durability Invariant**: Persists assistant tool-call message BEFORE executing tools
//! - Handles `FinishReason::Length` truncation stitching (32-char overlap, up to 4 nudges)

use std::time::{Duration, Instant};

use hermes_providers::{
    CompletionRequest, CompletionResponse, ProviderError, collect_stream_with_observer,
};
use hermes_types::redaction::log_stderr;
use hermes_types::session_rules::repair_message_sequence;
use hermes_types::traits::{BudgetVerdict, RuntimeTelemetryEvent, ToolContext};
use hermes_types::wire::{Message, MessageContent, Role, StreamEvent, TokenUsage, ToolCall};

use crate::agent::{AIAgent, TurnEvent, TurnOutcome};
use crate::compaction::{
    ContextCompressor, MAX_SINGLE_TOOL_RESULT_CHARS, emergency_compact, truncate_head_tail,
};
use crate::sanitize::{repair_tool_call_arguments, strip_leaked_xml_tools, strip_think_blocks};
use crate::state_machine::{
    CONTINUATION_NUDGE_TEXT, TurnAction, decide_turn_action, is_context_overflow_error,
    join_truncated_parts,
};
use crate::{CoreError, CoreResult};

const MAX_API_RETRIES: usize = 3;
const TURN_LEASE_TTL: Duration = Duration::from_secs(300);

/// RAII guard guaranteeing `session_turn_leases` is released on normal return, error,
/// future drop/cancellation, or panic (Wave 3 Bug #1).
struct TurnLeaseGuard {
    db: std::sync::Arc<hermes_memory::sqlite::SessionDb>,
    session_id: String,
    holder: String,
}

impl Drop for TurnLeaseGuard {
    fn drop(&mut self) {
        if let Err(e) = self.db.release_turn_lease(&self.session_id, &self.holder) {
            log_stderr(
                "WARN",
                "core",
                &format!("failed to release turn lease for {}: {e}", self.session_id),
            );
        }
    }
}

/// Execute one complete user turn through the Hermes runtime loop.
pub async fn run_conversation(agent: &mut AIAgent, user_input: &str) -> CoreResult<TurnOutcome> {
    run_conversation_content(agent, MessageContent::Text(user_input.to_string())).await
}

/// Execute one complete user turn with plain text or multimodal `MessageContent::Parts`.
pub async fn run_conversation_content(
    agent: &mut AIAgent,
    user_content: MessageContent,
) -> CoreResult<TurnOutcome> {
    let session_id = agent.session_id.clone();
    let lease_holder = format!("hermes-rs-{}", std::process::id());

    // 1. Acquire durable turn lease if SessionDb is attached (auto-released via RAII Drop).
    let _lease_guard = if let Some(ref db) = agent.db {
        let acquired = db.acquire_turn_lease(&session_id, &lease_holder, TURN_LEASE_TTL)?;
        if !acquired {
            return Err(CoreError::LeaseBusy(session_id));
        }
        Some(TurnLeaseGuard {
            db: std::sync::Arc::clone(db),
            session_id: session_id.clone(),
            holder: lease_holder.clone(),
        })
    } else {
        None
    };

    run_conversation_inner(agent, user_content).await
}

async fn run_conversation_inner(
    agent: &mut AIAgent,
    user_content: MessageContent,
) -> CoreResult<TurnOutcome> {
    let turn_token = agent.interrupts.begin_turn(&agent.session_id);
    let started = Instant::now();

    // Ensure system prompt is assembled and frozen at slot 0.
    let sys_prompt = agent.ensure_system_prompt();
    if agent.messages.is_empty() {
        agent.messages.push(Message::system(sys_prompt));
    }

    // Record checkpoint before mutating transcript with the new user turn.
    agent.checkpoints.record(agent.messages.len(), "turn_start");

    // Append and persist the user turn.
    let user_msg = Message::user(user_content);
    agent.push_and_persist(user_msg)?;
    agent.review_signals.record_user_turn();

    let mut api_calls = 0usize;
    let mut tool_iterations = 0usize;
    let mut total_usage = TokenUsage::default();
    let mut continuation_count = 0usize;
    let mut truncated_parts: Vec<String> = Vec::new();
    let mut current_max_tokens = agent.config.max_tokens.unwrap_or(8192);
    let mut used_fallback_model = false;
    let mut turn_tool_calls: Vec<ToolCall> = Vec::new();
    let mut turn_tool_results: Vec<(String, String)> = Vec::new();

    loop {
        if turn_token.is_cancelled() {
            let reason = agent
                .interrupts
                .interrupt_reason()
                .unwrap_or_else(|| "interrupted".to_string());
            let _ = agent.interrupts.take_back_undispatched_steers();
            return Err(CoreError::Interrupted(reason));
        }

        if let Some(max_iters) = agent.config.max_iterations
            && api_calls >= max_iters
        {
            return Err(CoreError::BudgetExceeded(format!(
                "reached max_iterations ({max_iters})"
            )));
        }
        if let Some(budget_s) = agent.config.run_budget_seconds
            && started.elapsed() >= Duration::from_secs(budget_s)
        {
            return Err(CoreError::BudgetExceeded(format!(
                "reached run_budget_seconds ({budget_s}s)"
            )));
        }

        // Preflight context gate -> compress under CompressionCommitFence if threshold hit.
        if agent.compressor.should_compress(
            &agent.messages,
            agent.config.context_length,
            current_max_tokens as usize,
        ) {
            run_compaction_under_fence(agent, current_max_tokens as usize).await?;
        }

        // Repair message sequence before sending to strict providers.
        let (repaired, _) = repair_message_sequence(std::mem::take(&mut agent.messages));
        agent.messages = repaired;

        // Fetch active tool definitions.
        let tools = if let Some(ref dispatcher) = agent.tool_dispatcher {
            dispatcher
                .get_definitions(&agent.config.enabled_toolsets)
                .await?
        } else {
            Vec::new()
        };

        // Preflight hard budget guardrail check (Fase 10).
        if let Some(ref guard) = agent.budget_guard {
            match guard.check_budget(&agent.session_id, "default", &agent.config.model) {
                BudgetVerdict::HardStop { reason } => {
                    if let Some(ref sink) = agent.telemetry {
                        sink.emit(RuntimeTelemetryEvent {
                            kind: "budget_warning".to_string(),
                            session_id: Some(agent.session_id.clone()),
                            detail: format!("budget hard stop: {reason}"),
                            latency_ms: None,
                            cost_usd: None,
                        });
                    }
                    log_stderr("WARN", "budget", &format!("HardStop: {reason}"));
                    return Err(CoreError::BudgetExceeded(reason));
                }
                BudgetVerdict::DowngradeToModel {
                    fallback_model,
                    reason,
                } => {
                    if let Some(ref sink) = agent.telemetry {
                        sink.emit(RuntimeTelemetryEvent {
                            kind: "budget_warning".to_string(),
                            session_id: Some(agent.session_id.clone()),
                            detail: format!("budget downgrade -> {fallback_model}: {reason}"),
                            latency_ms: None,
                            cost_usd: None,
                        });
                    }
                    log_stderr(
                        "WARN",
                        "budget",
                        &format!("downgrading model to {fallback_model}: {reason}"),
                    );
                    agent.config.model = fallback_model;
                }
                BudgetVerdict::Allow {
                    warning: Some(w), ..
                } => {
                    if let Some(ref sink) = agent.telemetry {
                        sink.emit(RuntimeTelemetryEvent {
                            kind: "budget_warning".to_string(),
                            session_id: Some(agent.session_id.clone()),
                            detail: w.clone(),
                            latency_ms: None,
                            cost_usd: None,
                        });
                    }
                    log_stderr("WARN", "budget", &w);
                }
                BudgetVerdict::Allow { warning: None, .. } => {}
            }
        }

        if api_calls == 0
            && let Some(ref sink) = agent.telemetry
        {
            sink.emit(RuntimeTelemetryEvent {
                kind: "turn_start".to_string(),
                session_id: Some(agent.session_id.clone()),
                detail: format!(
                    "model={} platform={}",
                    agent.config.model, agent.config.platform
                ),
                latency_ms: None,
                cost_usd: None,
            });
        }

        let api_started = Instant::now();
        // Inner API retry & failover loop.
        let mut response = match call_api_with_retry(
            agent,
            &tools,
            current_max_tokens,
            &mut used_fallback_model,
            &mut api_calls,
        )
        .await
        {
            Ok(ApiAttempt::Response(resp)) => *resp,
            Ok(ApiAttempt::Redirected) => {
                // Active HTTP request was aborted by `redirect()`; drain steers and re-enter loop.
                drain_steers_into_messages(agent)?;
                continue;
            }
            Err(e) => {
                log_stderr(
                    "ERROR",
                    "core",
                    &format!("API call failed (session={}): {e}", agent.session_id),
                );
                agent.emit_turn_event(TurnEvent::TurnError(e.to_string()));
                return Err(e);
            }
        };
        let api_latency_ms = api_started.elapsed().as_millis() as u64;

        let mut call_cost_usd: Option<f64> = None;
        if let Some(ref u) = response.usage {
            total_usage.accumulate(u);
            if let Some(ref db) = agent.db
                && let Err(e) =
                    db.record_usage(&agent.session_id, &agent.config.model, "provider", u)
            {
                log_stderr(
                    "WARN",
                    "core",
                    &format!("failed to record session usage: {e}"),
                );
            }
            if let Some(ref guard) = agent.budget_guard {
                match guard.record_usage(&agent.session_id, "default", &agent.config.model, u) {
                    Ok(cost) => call_cost_usd = Some(cost),
                    Err(e) => {
                        log_stderr(
                            "WARN",
                            "budget",
                            &format!("failed to record budget usage: {e}"),
                        );
                    }
                }
            }
        }
        if let Some(ref sink) = agent.telemetry {
            sink.emit(RuntimeTelemetryEvent {
                kind: "llm_latency".to_string(),
                session_id: Some(agent.session_id.clone()),
                detail: format!(
                    "model={} in={} out={}",
                    agent.config.model,
                    response.usage.map_or(0, |u| u.input_tokens),
                    response.usage.map_or(0, |u| u.output_tokens),
                ),
                latency_ms: Some(api_latency_ms),
                cost_usd: call_cost_usd,
            });
        }

        let prompt_tokens = response.usage.map_or_else(
            || ContextCompressor::estimate_tokens(&agent.messages),
            |u| u.input_tokens as usize,
        );

        let mut inline_tool_call_truncated = false;
        if response
            .message
            .tool_calls
            .as_ref()
            .is_none_or(Vec::is_empty)
            && let Some(raw_text) = response
                .message
                .content
                .as_ref()
                .map(MessageContent::as_text)
        {
            match extract_inline_json_tool_calls(&raw_text) {
                InlineToolExtraction::None => {}
                InlineToolExtraction::Parsed {
                    clean_prefix,
                    tool_calls,
                } => {
                    response.message.tool_calls = Some(tool_calls);
                    response.message.content = if clean_prefix.is_empty() {
                        None
                    } else {
                        Some(MessageContent::Text(clean_prefix))
                    };
                }
                InlineToolExtraction::Truncated { clean_prefix } => {
                    response.message.content = if clean_prefix.is_empty() {
                        None
                    } else {
                        Some(MessageContent::Text(clean_prefix))
                    };
                    inline_tool_call_truncated = true;
                }
            }
        }

        let has_tool_calls = response
            .message
            .tool_calls
            .as_ref()
            .is_some_and(|v| !v.is_empty());

        let action = if inline_tool_call_truncated {
            let headroom = agent.config.context_length.saturating_sub(prompt_tokens);
            if continuation_count < crate::state_machine::MAX_CONTINUATION_NUDGES
                && headroom > crate::state_machine::MIN_CONTINUATION_HEADROOM
            {
                let boosted = (current_max_tokens.saturating_mul(2))
                    .min(headroom.min(u32::MAX as usize) as u32)
                    .max(current_max_tokens);
                TurnAction::RetryTruncatedToolCall {
                    boosted_max_tokens: boosted,
                }
            } else {
                TurnAction::Finalize
            }
        } else {
            decide_turn_action(
                response.finish_reason,
                has_tool_calls,
                continuation_count,
                current_max_tokens,
                prompt_tokens,
                agent.config.context_length,
                agent.fallback_transport.is_some() && !used_fallback_model,
            )
        };

        match action {
            TurnAction::ExecuteTools => {
                let mut asst_msg = response.message;
                // Repair any malformed tool-call JSON arguments before persisting & dispatching.
                if let Some(ref mut tcs) = asst_msg.tool_calls {
                    for tc in tcs.iter_mut() {
                        tc.function.arguments = repair_tool_call_arguments(&tc.function.arguments);
                    }
                }
                let calls: Vec<ToolCall> = asst_msg.tool_calls.clone().unwrap_or_default();

                // DURABILITY INVARIANT: Persist assistant tool-call message BEFORE executing tools!
                agent.push_and_persist(asst_msg)?;

                let tool_ctx = ToolContext {
                    session_id: agent.session_id.clone(),
                    task_id: agent.task_id.clone(),
                    platform: agent.config.platform.clone(),
                    cwd: agent.config.cwd.clone(),
                    cancel_token: turn_token.clone(),
                    is_subagent: agent.config.is_subagent,
                    is_background_review: false,
                };

                let tool_started_at = Instant::now();
                for tc in &calls {
                    let preview: String = tc.function.arguments.chars().take(120).collect();
                    agent.emit_turn_event(TurnEvent::ToolStarted {
                        call_id: tc.id.clone(),
                        name: tc.function.name.clone(),
                        args_preview: preview,
                    });
                    if tc.function.name == "delegate_task" {
                        agent.emit_turn_event(TurnEvent::SubagentUpdate {
                            id: tc.id.clone(),
                            role: "subagent".to_string(),
                            status: "running".to_string(),
                        });
                    }
                }

                let results = if let Some(ref dispatcher) = agent.tool_dispatcher {
                    dispatcher.execute_batch(&calls, &tool_ctx).await?
                } else {
                    calls
                        .iter()
                        .map(|c| {
                            (
                                c.id.clone(),
                                hermes_types::wire::ToolResult::error(
                                    "no ToolDispatcher configured",
                                ),
                            )
                        })
                        .collect()
                };
                let tool_elapsed_ms = tool_started_at.elapsed().as_millis() as u64;

                // Persist tool results in exact call order.
                for (tc, (_cid, res)) in calls.iter().zip(results) {
                    let ok = !res.is_error;
                    agent.emit_turn_event(TurnEvent::ToolFinished {
                        call_id: tc.id.clone(),
                        name: tc.function.name.clone(),
                        ok,
                        latency_ms: tool_elapsed_ms,
                    });
                    if tc.function.name == "delegate_task" {
                        agent.emit_turn_event(TurnEvent::SubagentUpdate {
                            id: tc.id.clone(),
                            role: "subagent".to_string(),
                            status: if ok { "completed" } else { "failed" }.to_string(),
                        });
                    }
                    turn_tool_calls.push(tc.clone());
                    let raw_tool_text = res.content.as_text();
                    let bounded_content =
                        if raw_tool_text.chars().count() > MAX_SINGLE_TOOL_RESULT_CHARS {
                            MessageContent::Text(truncate_head_tail(
                                &raw_tool_text,
                                MAX_SINGLE_TOOL_RESULT_CHARS,
                            ))
                        } else {
                            res.content
                        };
                    turn_tool_results.push((tc.function.name.clone(), bounded_content.as_text()));
                    let tool_msg = Message::tool_result(
                        tc.id.clone(),
                        tc.function.name.clone(),
                        bounded_content,
                    );
                    agent.push_and_persist(tool_msg)?;
                }

                tool_iterations += 1;
                agent.review_signals.record_tool_iteration();

                // Drain any steer messages buffered while tools were executing.
                drain_steers_into_messages(agent)?;
                continuation_count = 0;
                truncated_parts.clear();
            }

            TurnAction::ContinueTruncatedText => {
                let fragment = response
                    .message
                    .content
                    .as_ref()
                    .map(MessageContent::as_text)
                    .unwrap_or_default();
                if !fragment.is_empty() {
                    truncated_parts.push(fragment.clone());
                }
                agent.messages.push(Message::assistant(fragment));
                agent.messages.push(Message::user(CONTINUATION_NUDGE_TEXT));
                continuation_count += 1;
            }

            TurnAction::RetryTruncatedToolCall { boosted_max_tokens } => {
                current_max_tokens = boosted_max_tokens;
                continuation_count += 1;
            }

            TurnAction::FallbackOnRefusal => {
                used_fallback_model = true;
            }

            TurnAction::Finalize => {
                let raw_text = response
                    .message
                    .content
                    .as_ref()
                    .map(MessageContent::as_text)
                    .unwrap_or_default();

                let combined = if truncated_parts.is_empty() {
                    raw_text
                } else {
                    if !raw_text.is_empty() {
                        truncated_parts.push(raw_text);
                    }
                    // Collapse temporary continuation fragment/nudge pairs before persisting final reply.
                    let drop_count = continuation_count * 2;
                    let keep_len = agent.messages.len().saturating_sub(drop_count);
                    agent.messages.truncate(keep_len);
                    join_truncated_parts(&truncated_parts)
                };

                let mut cleaned = strip_leaked_xml_tools(&strip_think_blocks(&combined))
                    .trim()
                    .to_owned();
                match extract_inline_json_tool_calls(&cleaned) {
                    InlineToolExtraction::None => {}
                    InlineToolExtraction::Parsed { clean_prefix, .. }
                    | InlineToolExtraction::Truncated { clean_prefix } => {
                        cleaned = clean_prefix;
                    }
                }

                // Guard against empty visible content on reasoning-only or tool-only completions (Wave 3 Bug #5).
                if cleaned.is_empty() {
                    let had_reasoning = response
                        .message
                        .reasoning
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty())
                        || response
                            .message
                            .reasoning_content
                            .as_deref()
                            .is_some_and(|s| !s.trim().is_empty());
                    if tool_iterations > 0 {
                        cleaned = "Completed the requested tool action(s).".to_string();
                    } else if had_reasoning {
                        cleaned = "I finished reasoning on your request, but the model did not return a final visible answer (try retrying or switching models).".to_string();
                    }
                }

                let mut final_msg = response.message;
                final_msg.content = if cleaned.is_empty() {
                    None
                } else {
                    Some(MessageContent::Text(cleaned.clone()))
                };
                final_msg.finish_reason = Some(response.finish_reason);
                agent.push_and_persist(final_msg)?;

                // Optional Fase 12 Time-Travel Replay trace capture.
                if agent.record_replay_traces
                    && let Some(ref db) = agent.db
                    && let Ok(store) =
                        hermes_memory::replay::ReplayStore::new(std::sync::Arc::clone(db))
                {
                    let turn_index = store.next_turn_index(&agent.session_id).unwrap_or(0);
                    let sys_text = agent
                        .messages
                        .first()
                        .and_then(|m| m.content.as_ref())
                        .map(MessageContent::as_text)
                        .unwrap_or_default();
                    let pricing = hermes_memory::budget::resolve_model_pricing(
                        &agent.config.model,
                        &std::collections::BTreeMap::new(),
                    );
                    let rec = hermes_memory::replay::ReplayTraceRecord {
                        session_id: agent.session_id.clone(),
                        turn_index,
                        system_prompt_hash: hermes_memory::replay::hash_system_prompt(&sys_text),
                        messages_json: serde_json::to_string(&agent.messages).unwrap_or_default(),
                        tool_calls_json: serde_json::to_string(&turn_tool_calls)
                            .unwrap_or_default(),
                        tool_results_json: serde_json::to_string(&turn_tool_results)
                            .unwrap_or_default(),
                        model: agent.config.model.clone(),
                        latency_ms: started.elapsed().as_millis() as u64,
                        input_tokens: total_usage.input_tokens,
                        output_tokens: total_usage.output_tokens,
                        cost_usd: pricing.compute_cost_usd(&total_usage),
                        created_at: chrono::Utc::now().to_rfc3339(),
                    };
                    if let Err(e) = store.record_trace(&rec) {
                        log_stderr(
                            "WARN",
                            "replay",
                            &format!("failed to record replay trace: {e}"),
                        );
                    }
                }

                // Auto-index new messages into `ext_embeddings` when semantic memory is enabled.
                if let Some(ref sem_idx) = agent.semantic_index {
                    let idx = std::sync::Arc::clone(sem_idx);
                    let sid = agent.session_id.clone();
                    tokio::spawn(async move {
                        if let Err(e) = idx.backfill_session(&sid).await {
                            log_stderr(
                                "WARN",
                                "semantic",
                                &format!("failed to backfill embeddings for session {sid}: {e}"),
                            );
                        }
                    });
                }

                let final_pricing = hermes_memory::budget::resolve_model_pricing(
                    &agent.config.model,
                    &std::collections::BTreeMap::new(),
                );
                let final_cost_usd = final_pricing.compute_cost_usd(&total_usage);
                if let Some(ref sink) = agent.telemetry {
                    sink.emit(RuntimeTelemetryEvent {
                        kind: "turn_end".to_string(),
                        session_id: Some(agent.session_id.clone()),
                        detail: format!(
                            "model={} calls={} tools={}",
                            agent.config.model, api_calls, tool_iterations
                        ),
                        latency_ms: Some(started.elapsed().as_millis() as u64),
                        cost_usd: Some(final_cost_usd),
                    });
                }
                agent.emit_turn_event(TurnEvent::TurnFinished {
                    final_text: cleaned.clone(),
                    tokens: total_usage.total_tokens(),
                    cost_usd: final_cost_usd,
                });

                return Ok(TurnOutcome {
                    final_text: cleaned,
                    finish_reason: response.finish_reason,
                    api_calls,
                    tool_iterations,
                    usage: total_usage,
                    should_review_memory: agent.review_signals.should_review_memory(),
                    should_review_skill: agent.review_signals.should_review_skill(),
                });
            }
        }
    }
}

enum ApiAttempt {
    Response(Box<CompletionResponse>),
    Redirected,
}

async fn call_api_with_retry(
    agent: &mut AIAgent,
    tools: &[hermes_types::wire::ToolDefinition],
    max_tokens: u32,
    used_fallback: &mut bool,
    api_calls: &mut usize,
) -> CoreResult<ApiAttempt> {
    let mut attempt = 0usize;
    let mut compacted_on_overflow = false;

    loop {
        let req_token = agent.interrupts.begin_api_request();
        let transport = if *used_fallback {
            agent
                .fallback_transport
                .as_ref()
                .unwrap_or(&agent.transport)
                .clone()
        } else {
            agent.transport.clone()
        };

        let mut req = CompletionRequest::new(agent.config.model.clone(), agent.messages.clone());
        req.tools = tools.to_vec();
        req.max_tokens = Some(max_tokens);
        req.temperature = agent.config.temperature;
        req.reasoning_effort = agent.config.reasoning_effort;
        req.stream = agent.config.streaming;
        req.session_id = Some(agent.session_id.clone());

        *api_calls += 1;
        let stream_res = match transport.stream(req, req_token).await {
            Ok(stream) => {
                let tx_opt = agent.turn_events.clone();
                collect_stream_with_observer(stream, |ev| {
                    if let Some(ref tx) = tx_opt {
                        match ev {
                            StreamEvent::TextDelta { text } if !text.is_empty() => {
                                let _ = tx.send(TurnEvent::TextDelta(text.clone()));
                            }
                            StreamEvent::ReasoningDelta { text } if !text.is_empty() => {
                                let _ = tx.send(TurnEvent::ThinkingDelta(text.clone()));
                            }
                            _ => {}
                        }
                    }
                })
                .await
            }
            Err(e) => Err(e),
        };
        match stream_res {
            Ok(resp) => return Ok(ApiAttempt::Response(Box::new(resp))),
            Err(ProviderError::Cancelled) => {
                if agent.interrupts.is_interrupted() {
                    let reason = agent
                        .interrupts
                        .interrupt_reason()
                        .unwrap_or_else(|| "interrupted".to_string());
                    return Err(CoreError::Interrupted(reason));
                }
                // Only request_token was cancelled (via `redirect()`), not turn_token!
                return Ok(ApiAttempt::Redirected);
            }
            Err(err) if is_context_overflow_error(&err) && !compacted_on_overflow => {
                compacted_on_overflow = true;
                run_compaction_under_fence(agent, max_tokens as usize).await?;
                // If normal compaction left a giant tail (e.g. <20 messages with huge tool outputs),
                // escalate to `emergency_compact` so the retry fits within model context (Wave 6).
                let usable = agent
                    .config
                    .context_length
                    .saturating_sub(max_tokens as usize)
                    .max(4096);
                let target_tokens = (usable * 3) / 4;
                let before_emergency = ContextCompressor::estimate_tokens(&agent.messages);
                if before_emergency > target_tokens || before_emergency > 0 {
                    let fence = agent.interrupts.fence();
                    let _write_guard = fence.write().await;
                    let compacted = emergency_compact(&agent.messages, target_tokens);
                    let after_emergency = ContextCompressor::estimate_tokens(&compacted);
                    log_stderr(
                        "WARN",
                        "core",
                        &format!(
                            "context overflow emergency_compact: {before_emergency} -> {after_emergency} est. tokens (target={target_tokens})"
                        ),
                    );
                    agent.messages = compacted;
                    agent.prompt_builder.invalidate();
                }
            }
            Err(err)
                if err.is_unauthorized()
                    && agent.fallback_transport.is_some()
                    && !*used_fallback =>
            {
                *used_fallback = true;
            }
            Err(err) if err.is_retryable() && attempt < MAX_API_RETRIES => {
                attempt += 1;
                let backoff_ms = 50u64.saturating_mul(1u64 << attempt.min(5));
                tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
            }
            Err(err) => return Err(CoreError::Provider(err)),
        }
    }
}

async fn run_compaction_under_fence(agent: &mut AIAgent, max_tokens: usize) -> CoreResult<()> {
    let fence = agent.interrupts.fence();
    let _write_guard = fence.write().await;

    let outcome = agent
        .compressor
        .compress(&agent.messages, agent.config.context_length, max_tokens)
        .await?;
    if outcome.compressed {
        agent.messages = outcome.messages;
        agent.prompt_builder.invalidate();
        if agent
            .messages
            .first()
            .is_some_and(|m| m.role == Role::System)
        {
            let rebuilt = agent.ensure_system_prompt();
            if let Some(first) = agent.messages.first_mut() {
                first.content = Some(MessageContent::Text(rebuilt));
            }
        }
    }
    Ok(())
}

fn drain_steers_into_messages(agent: &mut AIAgent) -> CoreResult<()> {
    let steers = agent.interrupts.drain_pending_steers();
    for steer in steers {
        agent.push_and_persist(Message::user(steer.text))?;
    }
    Ok(())
}

/// Result of inspecting assistant text for leaked inline JSON `{"tool_calls":[...]}` payloads.
#[derive(Debug, Clone, PartialEq)]
pub enum InlineToolExtraction {
    None,
    Parsed {
        clean_prefix: String,
        tool_calls: Vec<ToolCall>,
    },
    Truncated {
        clean_prefix: String,
    },
}

/// Detects and extracts inline JSON `{"tool_calls":[...]}` blocks (plain or inside fenced
/// ```` ```json ... ``` ```` blocks) emitted in assistant text by proxy/compat models.
pub fn extract_inline_json_tool_calls(content: &str) -> InlineToolExtraction {
    let bytes = content.as_bytes();
    let needle = "\"tool_calls\"";
    let mut search_from = 0usize;
    let mut brace_start = None;

    while let Some(rel) = content[search_from..].find(needle) {
        let key_pos = search_from + rel;
        // Walk backwards across ASCII whitespace to see if `{` immediately precedes `"tool_calls"`.
        let mut back = key_pos;
        while back > 0 && bytes[back - 1].is_ascii_whitespace() {
            back -= 1;
        }
        if back > 0 && bytes[back - 1] == b'{' {
            // Confirm `:` follows `"tool_calls"` after optional whitespace.
            let mut fwd = key_pos + needle.len();
            while fwd < bytes.len() && bytes[fwd].is_ascii_whitespace() {
                fwd += 1;
            }
            if fwd < bytes.len() && bytes[fwd] == b':' {
                brace_start = Some(back - 1);
                break;
            }
        }
        search_from = key_pos + needle.len();
    }

    let Some(start) = brace_start else {
        return InlineToolExtraction::None;
    };

    // Strip any immediately preceding fenced code block opener (e.g. ```json or ```) from prefix.
    let mut prefix_end = start;
    let before = content[..start].trim_end();
    if let Some(fence_line_start) = before.rfind("```") {
        let after_fence = &before[fence_line_start + 3..];
        if !after_fence.contains('\n')
            && after_fence
                .trim()
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            prefix_end = fence_line_start;
        }
    }
    let clean_prefix = content[..prefix_end].trim_end().to_string();

    // Scan forward from `{` to find matching `}`, respecting JSON string literals and escapes.
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    let mut brace_end = None;

    for (offset, ch) in content[start..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    brace_end = Some(start + offset + 1);
                    break;
                }
            }
            _ => {}
        }
    }

    let Some(end) = brace_end else {
        return InlineToolExtraction::Truncated { clean_prefix };
    };

    let json_slice = &content[start..end];
    let Ok(val) = serde_json::from_str::<serde_json::Value>(json_slice) else {
        return InlineToolExtraction::Truncated { clean_prefix };
    };
    let Some(arr) = val.get("tool_calls").and_then(|v| v.as_array()) else {
        return InlineToolExtraction::Truncated { clean_prefix };
    };
    if arr.is_empty() {
        return InlineToolExtraction::Truncated { clean_prefix };
    }

    let mut calls = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let fn_obj = item.get("function").unwrap_or(item);
        let Some(name) = fn_obj
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return InlineToolExtraction::Truncated { clean_prefix };
        };
        let arguments = match fn_obj.get("arguments") {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(other) => serde_json::to_string(other).unwrap_or_else(|_| "{}".to_string()),
            None => "{}".to_string(),
        };
        calls.push(ToolCall {
            id: format!("call_inline_{idx}"),
            call_type: "function".to_string(),
            function: hermes_types::wire::ToolCallFunction {
                name: name.to_string(),
                arguments,
            },
            thought_signature: None,
            extra: std::collections::BTreeMap::new(),
        });
    }

    InlineToolExtraction::Parsed {
        clean_prefix,
        tool_calls: calls,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_inline_json_tool_calls_valid() {
        let content = "Saya akan menjalankan kode berikut:\n```json\n{\"tool_calls\":[{\"name\":\"execute_code\",\"arguments\":{\"code\":\"print(1)\"}}]}\n```";
        match extract_inline_json_tool_calls(content) {
            InlineToolExtraction::Parsed {
                clean_prefix,
                tool_calls,
            } => {
                assert_eq!(clean_prefix, "Saya akan menjalankan kode berikut:");
                assert_eq!(tool_calls.len(), 1);
                assert_eq!(tool_calls[0].id, "call_inline_0");
                assert_eq!(tool_calls[0].function.name, "execute_code");
                assert!(tool_calls[0].function.arguments.contains("print(1)"));
            }
            other => panic!("expected Parsed, got {other:?}"),
        }
    }

    #[test]
    fn test_extract_inline_json_tool_calls_truncated() {
        let content = "Sebentar, saya cek dulu.\n{\"tool_calls\":[{\"name\":\"execute_code\",\"arguments\":{\"code\":\"import os";
        match extract_inline_json_tool_calls(content) {
            InlineToolExtraction::Truncated { clean_prefix } => {
                assert_eq!(clean_prefix, "Sebentar, saya cek dulu.");
                assert!(!clean_prefix.contains("{\"tool_calls\""));
            }
            other => panic!("expected Truncated, got {other:?}"),
        }
    }
}
