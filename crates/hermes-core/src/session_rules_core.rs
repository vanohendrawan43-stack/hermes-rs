//! Fase 4 `session_rules/` modules mirrored 1:1 from `reference/hermes-agent/session_rules/`:
//! - `checkpoints.py`
//! - `safe_continuation.py`
//! - `tool_outcomes.py`
//! - `tool_call_uids.py`
//! - `recovery.py`, `results.py`, `turns.py`

use std::collections::{BTreeMap, HashSet};

use hermes_types::wire::{Message, MessageContent, Role, ToolCall};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

// =============================================================================
// session_rules/checkpoints.py
// =============================================================================

pub fn is_compaction_item(item: &Value) -> bool {
    item.get("type").and_then(Value::as_str) == Some("compaction")
}

pub fn is_usable_checkpoint(item: &Value) -> bool {
    is_compaction_item(item)
        && item
            .get("encrypted_content")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
}

pub fn has_compaction_checkpoint(items: &[Value]) -> bool {
    items.iter().any(is_usable_checkpoint)
}

pub fn without_checkpoints(items: &[Value]) -> Option<Vec<Value>> {
    if !items.iter().any(is_compaction_item) {
        return None;
    }
    Some(
        items
            .iter()
            .filter(|item| !is_compaction_item(item))
            .cloned()
            .collect(),
    )
}

// =============================================================================
// session_rules/tool_outcomes.py & results.py
// =============================================================================

/// Returns `true` if a tool result indicates an unfinished/cancelled/timed-out outcome.
pub fn is_unfinished_tool_result(msg: &Message) -> bool {
    if msg.role != Role::Tool {
        return false;
    }
    let text = msg
        .content
        .as_ref()
        .map(MessageContent::as_text)
        .unwrap_or_default()
        .to_ascii_lowercase();
    text.contains("interrupted")
        || text.contains("cancelled")
        || text.contains("canceled")
        || text.contains("timed out")
        || text.contains("unknown_effect")
}

/// Cap an error result string to 2048 chars (`tools/results.py` / `session_rules/results.py`).
pub fn cap_tool_error_result(text: &str) -> String {
    const MAX_ERR_CHARS: usize = 2048;
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= MAX_ERR_CHARS {
        text.to_owned()
    } else {
        let mut out: String = chars[..MAX_ERR_CHARS - 1].iter().collect();
        out.push('…');
        out
    }
}

// =============================================================================
// session_rules/tool_call_uids.py
// =============================================================================

/// Mint or normalize a `{tool_call_id: uid}` occurrence map for an assistant turn.
pub fn mint_tool_call_uids(
    existing: Option<&BTreeMap<String, Value>>,
    calls: &[ToolCall],
) -> BTreeMap<String, Value> {
    let mut uids = existing.cloned().unwrap_or_default();
    for call in calls {
        if !call.id.is_empty() && !uids.contains_key(&call.id) {
            uids.insert(
                call.id.clone(),
                Value::String(Uuid::new_v4().simple().to_string()),
            );
        }
    }
    uids
}

// =============================================================================
// session_rules/safe_continuation.py & recovery.py & turns.py
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContinuationReason {
    Eligible,
    FenceUnreadable,
    UnverifiedWorkerHold,
    UserStopped,
    PendingWait,
    FollowupAlreadyStarted,
    MissingTurnAnchor,
    AlreadyAnswered,
    ParallelToolRound,
    UnansweredToolCall,
    UnmatchedToolResult,
    UnverifiedToolResult,
    NoVerifiedToolResult,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeContinuationVerdict {
    pub eligible: bool,
    pub reason: ContinuationReason,
    pub completed_tool_call_ids: Vec<String>,
}

/// Evaluate whether a lost turn can be safely finished with an answer-only step
/// (`session_rules/safe_continuation.py`).
pub fn evaluate_safe_continuation(
    rows: &[Message],
    worker_hold: Option<bool>,
    user_stopped: Option<bool>,
    pending_wait: Option<bool>,
    followup_started: Option<bool>,
) -> SafeContinuationVerdict {
    let fences = [
        (worker_hold, ContinuationReason::UnverifiedWorkerHold),
        (user_stopped, ContinuationReason::UserStopped),
        (pending_wait, ContinuationReason::PendingWait),
        (followup_started, ContinuationReason::FollowupAlreadyStarted),
    ];
    for (val, reason) in fences {
        match val {
            Some(true) => {
                return SafeContinuationVerdict {
                    eligible: false,
                    reason,
                    completed_tool_call_ids: Vec::new(),
                };
            }
            None => {
                return SafeContinuationVerdict {
                    eligible: false,
                    reason: ContinuationReason::FenceUnreadable,
                    completed_tool_call_ids: Vec::new(),
                };
            }
            Some(false) => {}
        }
    }

    if rows.is_empty() || rows[0].role != Role::User {
        return SafeContinuationVerdict {
            eligible: false,
            reason: ContinuationReason::MissingTurnAnchor,
            completed_tool_call_ids: Vec::new(),
        };
    }

    let mut awaiting: Option<String> = None;
    let mut completed: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for msg in &rows[1..] {
        match msg.role {
            Role::Assistant => {
                if awaiting.is_some() {
                    return SafeContinuationVerdict {
                        eligible: false,
                        reason: ContinuationReason::UnansweredToolCall,
                        completed_tool_call_ids: completed,
                    };
                }
                let tcs = msg.tool_calls.as_deref().unwrap_or(&[]);
                if tcs.is_empty() {
                    let reason = if msg.has_payload() {
                        ContinuationReason::AlreadyAnswered
                    } else {
                        ContinuationReason::FollowupAlreadyStarted
                    };
                    return SafeContinuationVerdict {
                        eligible: false,
                        reason,
                        completed_tool_call_ids: completed,
                    };
                }
                if tcs.len() != 1 {
                    return SafeContinuationVerdict {
                        eligible: false,
                        reason: ContinuationReason::ParallelToolRound,
                        completed_tool_call_ids: completed,
                    };
                }
                let id = tcs[0].id.clone();
                if id.is_empty() || seen.contains(&id) {
                    return SafeContinuationVerdict {
                        eligible: false,
                        reason: ContinuationReason::UnmatchedToolResult,
                        completed_tool_call_ids: completed,
                    };
                }
                awaiting = Some(id);
            }
            Role::Tool => {
                let Some(expected) = awaiting.take() else {
                    return SafeContinuationVerdict {
                        eligible: false,
                        reason: ContinuationReason::UnmatchedToolResult,
                        completed_tool_call_ids: completed,
                    };
                };
                if msg.tool_call_id.as_deref() != Some(expected.as_str()) {
                    return SafeContinuationVerdict {
                        eligible: false,
                        reason: ContinuationReason::UnmatchedToolResult,
                        completed_tool_call_ids: completed,
                    };
                }
                if is_unfinished_tool_result(msg) {
                    return SafeContinuationVerdict {
                        eligible: false,
                        reason: ContinuationReason::UnverifiedToolResult,
                        completed_tool_call_ids: completed,
                    };
                }
                seen.insert(expected.clone());
                completed.push(expected);
            }
            _ => {}
        }
    }

    if awaiting.is_some() {
        return SafeContinuationVerdict {
            eligible: false,
            reason: ContinuationReason::UnansweredToolCall,
            completed_tool_call_ids: completed,
        };
    }
    if completed.is_empty() {
        return SafeContinuationVerdict {
            eligible: false,
            reason: ContinuationReason::NoVerifiedToolResult,
            completed_tool_call_ids: completed,
        };
    }

    SafeContinuationVerdict {
        eligible: true,
        reason: ContinuationReason::Eligible,
        completed_tool_call_ids: completed,
    }
}
