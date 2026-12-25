//! Pure, I/O-free domain rules mirrored 1:1 from `reference/hermes-agent/session_rules/`.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use chrono::{DateTime, Local, Utc};
use regex::Regex;
use uuid::Uuid;

use crate::wire::{Message, Role};

// =============================================================================
// session_rules/session_ids.py
// =============================================================================

/// Default random hex suffix length for interactive session IDs.
pub const DEFAULT_HEX_LEN: usize = 6;

static SESSION_ID_RECOGNIZERS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    let patterns = [
        r"^\d{8}_\d{6}_",
        r"^cron_[A-Za-z0-9][A-Za-z0-9._-]*_\d{8}_\d{6}$",
        r"^bg_(?:\d{6}_)?[0-9a-f]{6}$",
        r"^room_[0-9a-f]{32}$",
        r"^api_\d{9,}_[0-9a-f]{8}$",
        r"^api-[0-9a-f]{16}$",
        r"^run_[0-9a-f]{32}$",
        r"^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$",
    ];
    #[allow(clippy::expect_used)]
    patterns
        .into_iter()
        .map(|p| Regex::new(p).expect("valid static session ID regex"))
        .collect()
});

/// Returns `true` when `value` matches any known Hermes session ID shape.
/// Mirrors `session_rules/session_ids.py::is_known_session_id`.
pub fn is_known_session_id(value: &str) -> bool {
    SESSION_ID_RECOGNIZERS.iter().any(|re| re.is_match(value))
}

/// Mint a new `YYYYMMDD_HHMMSS_<hex>` session ID using the local clock.
/// Mirrors `session_rules/session_ids.py::new_session_id`.
pub fn new_session_id(now: Option<DateTime<Utc>>, hex_len: usize) -> String {
    let stamp = match now {
        Some(dt) => dt.format("%Y%m%d_%H%M%S").to_string(),
        None => Local::now().format("%Y%m%d_%H%M%S").to_string(),
    };
    let hex_full = Uuid::new_v4().simple().to_string();
    let clamped = hex_len.min(hex_full.len());
    format!("{stamp}_{}", &hex_full[..clamped])
}

// =============================================================================
// session_rules/surfaces.py
// =============================================================================

/// Map a creation/live label to its canonical `created_source` surface.
/// Mirrors `session_rules/surfaces.py::created_surface`.
pub fn created_surface(label: Option<&str>) -> Option<&str> {
    let raw = label?;
    match raw {
        "" | "local" | "unknown" => None,
        "cli" => Some("cli"),
        "tui" => Some("tui"),
        "gui" => Some("desktop"),
        "acp" => Some("acp"),
        // `tool` and `oneshot` keep their own stored label as provenance
        other => Some(other),
    }
}

// =============================================================================
// session_rules/tool_result_order.py
// =============================================================================

/// Repair a message sequence for strict LLM providers & KV prompt-cache stability:
/// 1. Pass 1 (`drop_stray_tool_results`): drop tool results not answering a call in
///    the immediately preceding assistant turn (or duplicate results for an already-answered call).
/// 2. Pass 2 (`prune_unanswered_tool_calls`): prune assistant tool calls that have no
///    matching tool result in the immediately following tool run; drop empty assistant turns.
/// 3. Pass 3 (`order_tool_results_by_call`): reorder each contiguous tool run into the
///    exact order of its preceding assistant `tool_calls` (only when every result maps
///    unambiguously 1:1 to a distinct call).
///
/// Returns `(repaired_messages, total_repairs)`.
pub fn repair_message_sequence(messages: Vec<Message>) -> (Vec<Message>, usize) {
    let (m1, r1) = drop_stray_tool_results(messages);
    let (m2, r2) = prune_unanswered_tool_calls(m1);
    let (m3, r3) = order_tool_results_by_call(m2);
    (m3, r1 + r2 + r3)
}

/// Pass 1: drop stray or duplicate tool results not belonging to the active assistant run.
pub fn drop_stray_tool_results(messages: Vec<Message>) -> (Vec<Message>, usize) {
    let mut repairs = 0usize;
    let mut filtered = Vec::with_capacity(messages.len());
    let mut active_call_ids: HashSet<String> = HashSet::new();
    let mut answered_call_ids: HashSet<String> = HashSet::new();

    for msg in messages {
        match msg.role {
            Role::Assistant => {
                active_call_ids.clear();
                answered_call_ids.clear();
                if let Some(ref tcs) = msg.tool_calls {
                    for tc in tcs {
                        if !tc.id.is_empty() {
                            active_call_ids.insert(tc.id.clone());
                        }
                    }
                }
                filtered.push(msg);
            }
            Role::User | Role::System | Role::Developer => {
                active_call_ids.clear();
                answered_call_ids.clear();
                filtered.push(msg);
            }
            Role::Tool => {
                let Some(ref cid) = msg.tool_call_id else {
                    repairs += 1;
                    continue;
                };
                if !active_call_ids.contains(cid) || answered_call_ids.contains(cid) {
                    repairs += 1;
                    continue;
                }
                answered_call_ids.insert(cid.clone());
                filtered.push(msg);
            }
        }
    }

    (filtered, repairs)
}

/// Pass 2: prune assistant `tool_calls` that lack a matching result in the immediately
/// following contiguous tool run.
pub fn prune_unanswered_tool_calls(messages: Vec<Message>) -> (Vec<Message>, usize) {
    let mut repairs = 0usize;
    let mut out = Vec::with_capacity(messages.len());
    let len = messages.len();

    let mut i = 0;
    while i < len {
        let mut msg = messages[i].clone();
        if msg.role == Role::Assistant
            && let Some(tcs) = msg.tool_calls.take()
        {
            // Collect tool_call_ids in the contiguous tool run immediately after i.
            let mut answered = HashSet::new();
            let mut j = i + 1;
            while j < len && messages[j].role == Role::Tool {
                if let Some(ref cid) = messages[j].tool_call_id {
                    answered.insert(cid.as_str());
                }
                j += 1;
            }
            let orig_len = tcs.len();
            let kept: Vec<_> = tcs
                .into_iter()
                .filter(|tc| answered.contains(tc.id.as_str()))
                .collect();
            if kept.len() != orig_len {
                repairs += 1;
            }
            if kept.is_empty() {
                if !msg.has_payload() {
                    i += 1;
                    continue;
                }
            } else {
                msg.tool_calls = Some(kept);
            }
        }
        out.push(msg);
        i += 1;
    }

    (out, repairs)
}

/// Pass 3: sort each contiguous tool run to match the order of its preceding assistant `tool_calls`.
pub fn order_tool_results_by_call(mut messages: Vec<Message>) -> (Vec<Message>, usize) {
    let mut repairs = 0usize;
    let len = messages.len();
    let mut i = 0;

    while i < len {
        if messages[i].role != Role::Assistant {
            i += 1;
            continue;
        }
        let Some(ref tcs) = messages[i].tool_calls else {
            i += 1;
            continue;
        };
        if tcs.len() < 2 {
            i += 1;
            continue;
        }

        let run_start = i + 1;
        let mut run_end = run_start;
        while run_end < len && messages[run_end].role == Role::Tool {
            run_end += 1;
        }
        let run_len = run_end - run_start;
        if run_len >= 2 {
            // Map distinct call ID -> slot index; bail out if call IDs are not distinct.
            let mut slot_by_id: HashMap<&str, usize> = HashMap::with_capacity(tcs.len());
            let mut distinct = true;
            for (idx, tc) in tcs.iter().enumerate() {
                if slot_by_id.insert(tc.id.as_str(), idx).is_some() {
                    distinct = false;
                    break;
                }
            }
            if distinct {
                let mut slots: Vec<usize> = Vec::with_capacity(run_len);
                let mut seen_slots = HashSet::with_capacity(run_len);
                let mut unambiguous = true;
                for m in &messages[run_start..run_end] {
                    match m
                        .tool_call_id
                        .as_deref()
                        .and_then(|id| slot_by_id.get(id).copied())
                    {
                        Some(slot) if seen_slots.insert(slot) => slots.push(slot),
                        _ => {
                            unambiguous = false;
                            break;
                        }
                    }
                }
                if unambiguous && !slots.windows(2).all(|w| w[0] <= w[1]) {
                    let mut paired: Vec<(usize, Message)> = slots
                        .into_iter()
                        .zip(messages[run_start..run_end].iter().cloned())
                        .collect();
                    paired.sort_by_key(|(slot, _)| *slot);
                    for (offset, (_, msg)) in paired.into_iter().enumerate() {
                        messages[run_start + offset] = msg;
                    }
                    repairs += 1;
                }
            }
        }
        i = run_end;
    }

    (messages, repairs)
}
