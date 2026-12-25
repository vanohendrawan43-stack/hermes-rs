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
