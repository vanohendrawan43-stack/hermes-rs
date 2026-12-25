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

use hermes_providers::{CompletionRequest, CompletionResponse, ProviderError};
use hermes_types::session_rules::repair_message_sequence;
use hermes_types::traits::{BudgetVerdict, ToolContext};
use hermes_types::wire::{Message, MessageContent, Role, TokenUsage, ToolCall};

use crate::agent::{AIAgent, TurnOutcome};
use crate::compaction::ContextCompressor;
use crate::sanitize::{repair_tool_call_arguments, strip_leaked_xml_tools, strip_think_blocks};
use crate::state_machine::{
    CONTINUATION_NUDGE_TEXT, TurnAction, decide_turn_action, is_context_overflow_error,
    join_truncated_parts,
};
use crate::{CoreError, CoreResult};

const MAX_API_RETRIES: usize = 3;
const TURN_LEASE_TTL: Duration = Duration::from_secs(300);

/// Execute one complete user turn through the Hermes runtime loop.
pub async fn run_conversation(agent: &mut AIAgent, user_input: &str) -> CoreResult<TurnOutcome> {
    let session_id = agent.session_id.clone();
    let lease_holder = format!("hermes-rs-{}", std::process::id());

    // 1. Acquire durable turn lease if SessionDb is attached.
    if let Some(ref db) = agent.db {
        let acquired = db.acquire_turn_lease(&session_id, &lease_holder, TURN_LEASE_TTL)?;
        if !acquired {
            return Err(CoreError::LeaseBusy(session_id));
        }
    }

    let result = run_conversation_inner(agent, user_input).await;

    // Always release turn lease on exit.
    if let Some(ref db) = agent.db {
        let _ = db.release_turn_lease(&session_id, &lease_holder);
    }

    result
}

async fn run_conversation_inner(agent: &mut AIAgent, user_input: &str) -> CoreResult<TurnOutcome> {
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
    let user_msg = Message::user(user_input);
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
                    return Err(CoreError::BudgetExceeded(reason));
                }
                BudgetVerdict::DowngradeToModel { fallback_model, .. } => {
                    agent.config.model = fallback_model;
                }
                BudgetVerdict::Allow { .. } => {}
            }
        }

        // Inner API retry & failover loop.
        let response = match call_api_with_retry(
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
            Err(e) => return Err(e),
        };

        if let Some(ref u) = response.usage {
            total_usage.accumulate(u);
            if let Some(ref db) = agent.db {
                let _ = db.record_usage(&agent.session_id, &agent.config.model, "provider", u);
            }
            if let Some(ref guard) = agent.budget_guard {
                let _ = guard.record_usage(&agent.session_id, "default", &agent.config.model, u);
            }
        }

        let prompt_tokens = response.usage.map_or_else(
            || ContextCompressor::estimate_tokens(&agent.messages),
            |u| u.input_tokens as usize,
        );

        let has_tool_calls = response
            .message
            .tool_calls
            .as_ref()
            .is_some_and(|v| !v.is_empty());

        let action = decide_turn_action(
            response.finish_reason,
            has_tool_calls,
            continuation_count,
            current_max_tokens,
            prompt_tokens,
            agent.config.context_length,
            agent.fallback_transport.is_some() && !used_fallback_model,
        );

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

                // Persist tool results in exact call order.
                for (tc, (_cid, res)) in calls.iter().zip(results) {
                    turn_tool_calls.push(tc.clone());
                    turn_tool_results.push((tc.function.name.clone(), res.content.as_text()));
                    let tool_msg =
                        Message::tool_result(tc.id.clone(), tc.function.name.clone(), res.content);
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

                let cleaned = strip_leaked_xml_tools(&strip_think_blocks(&combined))
                    .trim()
                    .to_owned();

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
                    let _ = store.record_trace(&rec);
                }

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
        match transport.complete(req, req_token).await {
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
