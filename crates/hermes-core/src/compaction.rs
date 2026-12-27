//! Pluggable `ContextEngine` trait & `ContextCompressor` mirrored 1:1 from
//! `agent/context_engine/contract.py` & `agent/context_compressor.py`.
//!
//! - Default trigger: 50% of usable `context_length - max_tokens`
//! - Protects first `protect_first_n = 3` and last `protect_last_n = 20` messages
//! - Tool-output pruning first -> iterative summary via `AuxiliaryLlm`
//! - Deterministic fallback summary when `AuxiliaryLlm` is unavailable or fails
//! - Optional micro-compaction & proactive tool-result pruning

use std::sync::Arc;

use async_trait::async_trait;
use hermes_types::config::CompressionConfig;
use hermes_types::traits::{AuxiliaryLlm, AuxiliaryLlmRequest};
use hermes_types::wire::{Message, MessageContent, Role};

use crate::CoreResult;

const PRUNED_TOOL_PLACEHOLDER: &str = "[tool output pruned during context compaction]";
const PROACTIVE_MIN_RESULT_CHARS: usize = 8000;
/// Maximum characters retained for a single recent tool output during tail demotion.
const MAX_RECENT_TOOL_CHARS: usize = 32_000;
/// Maximum characters retained for any single tool result pushed into `agent.messages` (Wave 6).
pub const MAX_SINGLE_TOOL_RESULT_CHARS: usize = 100_000;

/// UTF-8 char-safe head+tail truncation keeping both the beginning and end of large tool outputs.
pub fn truncate_head_tail(text: &str, max_chars: usize) -> String {
    let total_chars = text.chars().count();
    if total_chars <= max_chars || max_chars < 64 {
        return text.to_string();
    }
    let head_len = (max_chars * 2) / 3;
    let tail_len = max_chars.saturating_sub(head_len + 64);
    let head: String = text.chars().take(head_len).collect();
    let tail: String = text
        .chars()
        .skip(total_chars.saturating_sub(tail_len))
        .collect();
    let omitted = total_chars.saturating_sub(head_len + tail_len);
    format!("{head}\n\n... [truncated {omitted} chars of {total_chars} total] ...\n\n{tail}")
}

/// Token-budgeted tail protection (`agent/context_compressor_tail.py`, Wave 6):
/// When `messages` exceeds `max_tail_tokens`, demote the oldest `Role::Tool` outputs first
/// (`[tool output demoted for context budget: <N> chars]`), preserving the last 1-2 tool results
/// (which themselves are head+tail capped at `MAX_RECENT_TOOL_CHARS` if still over budget).
pub fn demote_stale_tail_tools(messages: &[Message], max_tail_tokens: usize) -> Vec<Message> {
    let mut out = messages.to_vec();
    if ContextCompressor::estimate_tokens(&out) <= max_tail_tokens {
        return out;
    }

    let tool_indices: Vec<usize> = out
        .iter()
        .enumerate()
        .filter_map(|(i, m)| (m.role == Role::Tool).then_some(i))
        .collect();
    let keep_recent = 2usize;
    let demotable_count = tool_indices.len().saturating_sub(keep_recent);

    // Pass 1: Demote oldest tool outputs outside the last 2 tool results.
    for &idx in tool_indices.iter().take(demotable_count) {
        if ContextCompressor::estimate_tokens(&out) <= max_tail_tokens {
            return out;
        }
        if let Some(ref content) = out[idx].content {
            let len = content.as_text().chars().count();
            if len > 128 {
                out[idx].content = Some(MessageContent::Text(format!(
                    "[tool output demoted for context budget: {len} chars]"
                )));
            }
        }
    }

    // Pass 2: Head+tail cap any remaining recent tool result > MAX_RECENT_TOOL_CHARS.
    for &idx in tool_indices.iter().skip(demotable_count) {
        if ContextCompressor::estimate_tokens(&out) <= max_tail_tokens {
            return out;
        }
        if let Some(ref content) = out[idx].content {
            let text = content.as_text();
            if text.chars().count() > MAX_RECENT_TOOL_CHARS {
                out[idx].content = Some(MessageContent::Text(truncate_head_tail(
                    &text,
                    MAX_RECENT_TOOL_CHARS,
                )));
            }
        }
    }

    // Pass 3: If still over budget, demote even the last 2 tool results down to a concise stub.
    for &idx in tool_indices.iter().skip(demotable_count) {
        if ContextCompressor::estimate_tokens(&out) <= max_tail_tokens {
            return out;
        }
        if let Some(ref content) = out[idx].content {
            let len = content.as_text().chars().count();
            if len > 512 {
                out[idx].content = Some(MessageContent::Text(format!(
                    "[tool output demoted for context budget: {len} chars]"
                )));
            }
        }
    }

    out
}

/// Aggressive emergency overflow compaction (`Wave 6 Bug #2`):
/// 1. Demotes oversized tool outputs in the tail (`demote_stale_tail_tools`).
/// 2. Steps down `protect_last_n` progressively (`20 -> 8 -> 4 -> 2`) while deterministically
///    summarizing middle turns until `estimate_tokens <= target_tokens`.
/// 3. Runs `repair_message_sequence` so no orphaned `tool_calls` are left behind.
pub fn emergency_compact(messages: &[Message], target_tokens: usize) -> Vec<Message> {
    let target = target_tokens.max(512);
    let mut current = demote_stale_tail_tools(messages, target);
    if ContextCompressor::estimate_tokens(&current) <= target {
        let (repaired, _) = hermes_types::session_rules::repair_message_sequence(current);
        return repaired;
    }

    let head_keep = usize::from(current.first().is_some_and(|m| m.role == Role::System));
    for keep_tail in [20usize, 8, 4, 2] {
        if current.len() <= head_keep + keep_tail + 1 {
            continue;
        }
        let tail_start = current.len().saturating_sub(keep_tail);
        if tail_start <= head_keep {
            continue;
        }
        let head = &current[..head_keep];
        let middle = &current[head_keep..tail_start];
        let tail = &current[tail_start..];

        let summary_text = ContextCompressor::build_deterministic_fallback(middle);
        let mut summary_msg = Message::user(format!(
            "[Emergency Context Compaction — {} earlier messages summarized]\n\n{}",
            middle.len(),
            summary_text
        ));
        summary_msg.compressed_summary = true;

        let mut candidate = Vec::with_capacity(head.len() + 1 + tail.len());
        candidate.extend_from_slice(head);
        candidate.push(summary_msg);
        candidate.extend_from_slice(tail);

        let (repaired, _) = hermes_types::session_rules::repair_message_sequence(candidate);
        current = demote_stale_tail_tools(&repaired, target);
        if ContextCompressor::estimate_tokens(&current) <= target {
            return current;
        }
    }

    // Final safety net: head+tail truncate any single giant non-system message.
    let per_msg_char_cap = (target * 2).max(2048);
    for msg in current.iter_mut().skip(head_keep) {
        if let Some(ref content) = msg.content {
            let text = content.as_text();
            if text.chars().count() > per_msg_char_cap {
                msg.content = Some(MessageContent::Text(truncate_head_tail(
                    &text,
                    per_msg_char_cap,
                )));
            }
        }
    }
    let (repaired, _) = hermes_types::session_rules::repair_message_sequence(current);
    repaired
}

/// Result of running context compaction.
#[derive(Debug, Clone)]
pub struct CompactionOutcome {
    pub messages: Vec<Message>,
    pub compressed: bool,
    pub used_fallback_summary: bool,
    pub estimated_tokens_before: usize,
    pub estimated_tokens_after: usize,
}

/// Pluggable context compaction engine (`agent/context_engine/contract.py::ContextEngine`).
#[async_trait]
pub trait ContextEngine: Send + Sync {
    fn should_compress(
        &self,
        messages: &[Message],
        context_length: usize,
        max_tokens: usize,
    ) -> bool;

    fn prune_tool_results_only(&self, messages: &[Message], min_chars: usize) -> Vec<Message>;

    async fn compress(
        &self,
        messages: &[Message],
        context_length: usize,
        max_tokens: usize,
    ) -> CoreResult<CompactionOutcome>;
}

/// Default Hermes context compressor (`agent/context_compressor.py::ContextCompressor`).
pub struct ContextCompressor {
    config: CompressionConfig,
    auxiliary: Option<Arc<dyn AuxiliaryLlm>>,
}

impl ContextCompressor {
    pub fn new(config: CompressionConfig, auxiliary: Option<Arc<dyn AuxiliaryLlm>>) -> Self {
        Self { config, auxiliary }
    }

    /// Rough model-independent token estimator (~4 chars/token + per-message overhead).
    pub fn estimate_tokens(messages: &[Message]) -> usize {
        messages
            .iter()
            .map(|m| {
                let text_chars = m.content.as_ref().map_or(0, |c| c.as_text().len());
                let tc_chars = m.tool_calls.as_ref().map_or(0, |v| {
                    v.iter()
                        .map(|tc| tc.function.name.len() + tc.function.arguments.len())
                        .sum()
                });
                let reasoning_chars = m.reasoning.as_ref().map_or(0, String::len);
                (text_chars + tc_chars + reasoning_chars) / 4 + 8
            })
            .sum()
    }

    fn build_deterministic_fallback(middle: &[Message]) -> String {
        let mut lines = vec!["[Deterministic Context Summary]".to_string()];
        for msg in middle.iter().take(24) {
            let preview = msg
                .content
                .as_ref()
                .map(|c| {
                    let t = c.as_text();
                    let trimmed = t.trim();
                    let chars: Vec<char> = trimmed.chars().take(160).collect();
                    chars.into_iter().collect::<String>()
                })
                .unwrap_or_default();
            if !preview.is_empty() {
                lines.push(format!("- {}: {}", msg.role.as_str(), preview));
            }
        }
        if middle.len() > 24 {
            lines.push(format!(
                "... ({} additional turns summarized)",
                middle.len() - 24
            ));
        }
        lines.join("\n")
    }
}

#[async_trait]
impl ContextEngine for ContextCompressor {
    fn should_compress(
        &self,
        messages: &[Message],
        context_length: usize,
        max_tokens: usize,
    ) -> bool {
        if !self.config.enabled || context_length == 0 {
            return false;
        }
        let usable = context_length.saturating_sub(max_tokens).max(1);
        let threshold = (usable as f64 * self.config.threshold_percent) as usize;
        Self::estimate_tokens(messages) >= threshold
    }

    fn prune_tool_results_only(&self, messages: &[Message], min_chars: usize) -> Vec<Message> {
        let threshold = if min_chars == 0 {
            PROACTIVE_MIN_RESULT_CHARS
        } else {
            min_chars
        };
        let protect_tail = self.config.protect_last_n.min(messages.len());
        let cutoff = messages.len().saturating_sub(protect_tail);

        messages
            .iter()
            .enumerate()
            .map(|(i, m)| {
                if i < cutoff
                    && m.role == Role::Tool
                    && m.content
                        .as_ref()
                        .is_some_and(|c| c.as_text().chars().count() >= threshold)
                {
                    let mut pruned = m.clone();
                    pruned.content =
                        Some(MessageContent::Text(PRUNED_TOOL_PLACEHOLDER.to_string()));
                    pruned
                } else {
                    m.clone()
                }
            })
            .collect()
    }

    async fn compress(
        &self,
        messages: &[Message],
        context_length: usize,
        max_tokens: usize,
    ) -> CoreResult<CompactionOutcome> {
        let before_tokens = Self::estimate_tokens(messages);
        if messages.len() <= self.config.protect_first_n + 2 {
            return Ok(CompactionOutcome {
                messages: messages.to_vec(),
                compressed: false,
                used_fallback_summary: false,
                estimated_tokens_before: before_tokens,
                estimated_tokens_after: before_tokens,
            });
        }

        // Step 1: Prune oversized old tool outputs first
        let pruned = self.prune_tool_results_only(messages, PROACTIVE_MIN_RESULT_CHARS);

        // Compute protected head & tail slices
        let head_end = self.config.protect_first_n.min(pruned.len());
        let max_tail = pruned.len().saturating_sub(head_end);
        let tail_len = self.config.protect_last_n.min(max_tail.saturating_sub(1));
        let tail_start = pruned.len().saturating_sub(tail_len);

        if tail_start <= head_end {
            let after = Self::estimate_tokens(&pruned);
            return Ok(CompactionOutcome {
                messages: pruned,
                compressed: after < before_tokens,
                used_fallback_summary: false,
                estimated_tokens_before: before_tokens,
                estimated_tokens_after: after,
            });
        }

        let head = &pruned[..head_end];
        let middle = &pruned[head_end..tail_start];
        let tail = &pruned[tail_start..];

        // Step 2: Summarize middle turns via AuxiliaryLlm (or deterministic fallback)
        let mut used_fallback = false;
        let summary_text = if let Some(ref aux) = self.auxiliary {
            let mut transcript = String::new();
            for m in middle {
                let text = m
                    .content
                    .as_ref()
                    .map(MessageContent::as_text)
                    .unwrap_or_default();
                transcript.push_str(&format!("[{}]: {}\n", m.role.as_str(), text));
            }
            let target_tokens = ((context_length.saturating_sub(max_tokens) as f64)
                * self.config.summary_target_ratio)
                .clamp(256.0, 4096.0) as u32;

            let req = AuxiliaryLlmRequest {
                task: "context_compression".to_string(),
                messages: vec![
                    Message::system(
                        "Summarize the conversation turns below concisely, preserving all key facts, file paths, decisions, errors, and unresolved tasks.",
                    ),
                    Message::user(transcript),
                ],
                model_override: None,
                temperature: Some(0.2),
                max_tokens: Some(target_tokens),
            };
            match aux.call_llm(req).await {
                Ok(resp) => {
                    let s = resp
                        .content
                        .as_ref()
                        .map(MessageContent::as_text)
                        .unwrap_or_default();
                    if s.trim().is_empty() {
                        used_fallback = true;
                        Self::build_deterministic_fallback(middle)
                    } else {
                        s
                    }
                }
                Err(_) => {
                    used_fallback = true;
                    Self::build_deterministic_fallback(middle)
                }
            }
        } else {
            used_fallback = true;
            Self::build_deterministic_fallback(middle)
        };

        let mut summary_msg = Message::user(format!(
            "[Conversation Summary — {} earlier messages compacted]\n\n{}",
            middle.len(),
            summary_text.trim()
        ));
        summary_msg.compressed_summary = true;

        let mut out = Vec::with_capacity(head.len() + 1 + tail.len());
        out.extend_from_slice(head);
        out.push(summary_msg);
        out.extend_from_slice(tail);

        // Enforce token-budgeted tail protection if tail tool outputs alone exceed 40% of usable context.
        let usable = context_length.saturating_sub(max_tokens).max(4096);
        let lean_tail_budget = ((usable as f64) * 0.40) as usize;
        if Self::estimate_tokens(&out) > lean_tail_budget {
            out = demote_stale_tail_tools(&out, lean_tail_budget);
        }

        let after_tokens = Self::estimate_tokens(&out);
        Ok(CompactionOutcome {
            messages: out,
            compressed: true,
            used_fallback_summary: used_fallback,
            estimated_tokens_before: before_tokens,
            estimated_tokens_after: after_tokens,
        })
    }
}
