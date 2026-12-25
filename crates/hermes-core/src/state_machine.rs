//! `finish_reason` state machine and truncation recovery mirrored 1:1 from
//! `agent/turn_response_check.py` & `agent/turn_truncation.py`.
//!
//! - `MAX_CONTINUATION_NUDGES = 4`
//! - `OVERLAP_DEDUP_CHARS = 32` (`join_truncated_parts`)
//! - `MIN_CONTINUATION_HEADROOM = 512`
//! - Context-overflow detection for automatic compaction + retry

use hermes_providers::ProviderError;
use hermes_types::wire::FinishReason;

pub const MAX_CONTINUATION_NUDGES: usize = 4;
pub const OVERLAP_DEDUP_CHARS: usize = 32;
pub const MIN_CONTINUATION_HEADROOM: usize = 512;

pub const CONTINUATION_NUDGE_TEXT: &str =
    "Continue exactly where you left off without repeating previous text.";

/// Next state decided by the `finish_reason` state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnAction {
    /// Emit final assistant response and exit loop.
    Finalize,
    /// Execute tool calls in the assistant message and continue loop.
    ExecuteTools,
    /// Send a continuation nudge (text was truncated at `finish_reason = length`).
    ContinueTruncatedText,
    /// Retry with boosted `max_tokens` (tool call was cut off by `length`).
    RetryTruncatedToolCall { boosted_max_tokens: u32 },
    /// Try fallback model on deterministic `content_filter` refusal.
    FallbackOnRefusal,
}

/// Evaluate the next `TurnAction` from the normalized `FinishReason` and turn state.
pub fn decide_turn_action(
    finish_reason: FinishReason,
    has_tool_calls: bool,
    continuation_count: usize,
    current_max_tokens: u32,
    prompt_tokens: usize,
    context_length: usize,
    has_fallback: bool,
) -> TurnAction {
    match finish_reason {
        FinishReason::ToolCalls => {
            if has_tool_calls {
                TurnAction::ExecuteTools
            } else {
                TurnAction::Finalize
            }
        }
        FinishReason::Stop => {
            if has_tool_calls {
                TurnAction::ExecuteTools
            } else {
                TurnAction::Finalize
            }
        }
        FinishReason::ContentFilter => {
            if has_fallback {
                TurnAction::FallbackOnRefusal
            } else {
                TurnAction::Finalize
            }
        }
        FinishReason::Length | FinishReason::Incomplete => {
            // Check context-window headroom before attempting any continuation.
            if context_length > 0
                && context_length.saturating_sub(prompt_tokens) < MIN_CONTINUATION_HEADROOM
            {
                return TurnAction::Finalize;
            }
            if has_tool_calls && continuation_count < MAX_CONTINUATION_NUDGES {
                return TurnAction::RetryTruncatedToolCall {
                    boosted_max_tokens: current_max_tokens.saturating_mul(2).clamp(4096, 65536),
                };
            }
            if continuation_count < MAX_CONTINUATION_NUDGES {
                TurnAction::ContinueTruncatedText
            } else {
                TurnAction::Finalize
            }
        }
    }
}

/// Stitch truncated text fragments together, deduplicating up to 32 overlapping
/// characters at each join boundary (`agent/conversation_loop.py::_join_truncated_parts`).
pub fn join_truncated_parts(parts: &[String]) -> String {
    let mut stitched = String::new();
    for part in parts {
        if part.is_empty() {
            continue;
        }
        if stitched.is_empty() {
            stitched.push_str(part);
            continue;
        }
        let max_overlap = OVERLAP_DEDUP_CHARS
            .min(stitched.chars().count())
            .min(part.chars().count());

        let stitched_chars: Vec<char> = stitched.chars().collect();
        let part_chars: Vec<char> = part.chars().collect();
        let mut overlap = 0usize;
        for k in (1..=max_overlap).rev() {
            if stitched_chars[stitched_chars.len() - k..] == part_chars[..k] {
                overlap = k;
                break;
            }
        }
        let remainder: String = part_chars[overlap..].iter().collect();
        stitched.push_str(&remainder);
    }
    stitched
}

/// Detect whether a `ProviderError` indicates context-window overflow so the loop
/// can trigger automatic compaction and retry.
pub fn is_context_overflow_error(err: &ProviderError) -> bool {
    match err {
        ProviderError::Http {
            status: 400 | 413 | 422,
            message,
            ..
        } => {
            let lower = message.to_ascii_lowercase();
            lower.contains("context length")
                || lower.contains("context_length_exceeded")
                || lower.contains("maximum context")
                || lower.contains("too many tokens")
                || lower.contains("prompt is too long")
                || lower.contains("token limit")
        }
        _ => false,
    }
}
