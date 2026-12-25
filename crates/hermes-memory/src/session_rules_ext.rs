//! Fase 3 `session_rules/` modules mirrored 1:1 from `reference/hermes-agent/session_rules/`:
//! - `activity.py`
//! - `display_kinds.py`
//! - `timestamps.py`
//! - `turn_spans.py`
//! - `legacy_local.py`, `local_create.py`, `replay_blocks.py`, `state_compat.py`

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

// =============================================================================
// session_rules/activity.py
// =============================================================================

pub const ACTIVITY_DESCRIPTION_MAX: usize = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ActivityProvenance {
    #[serde(rename = "unknown")]
    Unknown,
    #[serde(rename = "agent.compression")]
    AgentCompression,
    #[serde(rename = "agent.compression_timeout")]
    AgentCompressionTimeout,
    #[serde(rename = "agent.compression_cooldown")]
    AgentCompressionCooldown,
    #[serde(rename = "agent.compression_turnhold")]
    AgentCompressionTurnhold,
}

impl ActivityProvenance {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::AgentCompression => "agent.compression",
            Self::AgentCompressionTimeout => "agent.compression_timeout",
            Self::AgentCompressionCooldown => "agent.compression_cooldown",
            Self::AgentCompressionTurnhold => "agent.compression_turnhold",
        }
    }
}

/// Clamp free-form activity text to 120 chars with trailing `…`.
pub fn bound_activity_description(description: Option<&str>) -> String {
    let text = description.unwrap_or("").trim();
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= ACTIVITY_DESCRIPTION_MAX {
        text.to_owned()
    } else {
        let mut out: String = chars[..ACTIVITY_DESCRIPTION_MAX - 1].iter().collect();
        out.push('…');
        out
    }
}

pub fn normalize_activity_provenance(provenance: Option<&str>) -> ActivityProvenance {
    match provenance.unwrap_or("").trim() {
        "agent.compression" => ActivityProvenance::AgentCompression,
        "agent.compression_timeout" => ActivityProvenance::AgentCompressionTimeout,
        "agent.compression_cooldown" => ActivityProvenance::AgentCompressionCooldown,
        "agent.compression_turnhold" => ActivityProvenance::AgentCompressionTurnhold,
        _ => ActivityProvenance::Unknown,
    }
}

// =============================================================================
// session_rules/display_kinds.py
// =============================================================================

pub const INTERNAL_NOTIFICATION_DISPLAY_KIND: &str = "internal_notification";
pub const PRODUCER_NOTICE_DISPLAY_KINDS: &[&str] =
    &["process_complete", "async_delegation_complete"];
pub const MACHINERY_DISPLAY_KINDS: &[&str] = &[
    INTERNAL_NOTIFICATION_DISPLAY_KIND,
    "process_complete",
    "async_delegation_complete",
];
pub const PRESENTATION_KEY: &str = "presentation";
pub const NOTICE_PRESENTATION: &str = "notice";
pub const USER_PRESENTATION: &str = "user";
pub const NOTICE_PRODUCERS: &[&str] = &[
    "completion",
    "watch_match",
    "watch_disabled",
    "heartbeat",
    "async_delegation",
    "hook_wake",
    "kanban-wake",
    "cron",
];

pub fn is_machinery_display_kind(kind: Option<&str>) -> bool {
    kind.is_some_and(|k| MACHINERY_DISPLAY_KINDS.contains(&k))
}

pub fn identity_producer(identity: &str) -> Option<String> {
    if !identity.starts_with('[') {
        return None;
    }
    let arr: Vec<Value> = serde_json::from_str(identity).ok()?;
    arr.first()?.as_str().map(ToOwned::to_owned)
}

pub fn notice_presentation(metadata: Option<Map<String, Value>>) -> Map<String, Value> {
    let mut map = metadata.unwrap_or_default();
    map.insert(
        PRESENTATION_KEY.to_string(),
        Value::String(NOTICE_PRESENTATION.to_string()),
    );
    map
}

pub fn declare_user_presentation(
    display_kind: Option<&str>,
    metadata: Option<Map<String, Value>>,
) -> Map<String, Value> {
    let mut map = metadata.unwrap_or_default();
    if display_kind.is_some_and(|k| !k.is_empty()) {
        return map;
    }
    if let Some(existing) = map.get(PRESENTATION_KEY).and_then(Value::as_str)
        && (existing == NOTICE_PRESENTATION || existing == USER_PRESENTATION)
    {
        return map;
    }
    map.insert(
        PRESENTATION_KEY.to_string(),
        Value::String(USER_PRESENTATION.to_string()),
    );
    map
}

// =============================================================================
// session_rules/timestamps.py
// =============================================================================

static TIMESTAMP_PREFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(
        r"^\[(?:[A-Z][a-z]{2} \d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}(?: [^\]\r\n]+)?|\d{4}-\d{2}-\d{2}T[^\]]+)\]\s*",
    )
    .expect("valid TIMESTAMP_PREFIX_RE")
});

/// Strip one or more leading gateway timestamp prefixes (`[Tue 2026-04-28 13:40:53 CEST] `
/// or `[2026-04-13T17:02:06+0200] `).
pub fn strip_leading_timestamp_prefixes(content: &str) -> &str {
    let mut text = content;
    while let Some(m) = TIMESTAMP_PREFIX_RE.find(text) {
        text = &text[m.end()..];
    }
    text
}

// =============================================================================
// session_rules/turn_spans.py
// =============================================================================

/// Constituent span `(Option<uid>, char_len)` inside a merged consecutive-user turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnSpan {
    pub uid: Option<String>,
    pub len: usize,
}

/// Extract constituent text slices from `content` given `spans` joined by `"\n\n"`.
pub fn span_texts<'a>(content: &'a str, spans: &[TurnSpan]) -> Option<Vec<&'a str>> {
    if spans.is_empty() {
        return None;
    }
    let mut texts = Vec::with_capacity(spans.len());
    let mut pos = 0usize;
    for (i, span) in spans.iter().enumerate() {
        if i > 0 {
            if !content.get(pos..pos + 2).is_some_and(|s| s == "\n\n") {
                return None;
            }
            pos += 2;
        }
        let end = pos.checked_add(span.len)?;
        let slice = content.get(pos..end)?;
        texts.push(slice);
        pos = end;
    }
    if pos == content.len() {
        Some(texts)
    } else {
        None
    }
}

/// Replace the single constituent owned by `turn_uid` with `replacement` (empty drops it).
pub fn splice_turn_constituent(
    content: &str,
    spans: &[TurnSpan],
    replacement: &str,
    turn_uid: &str,
) -> Option<(String, Vec<TurnSpan>)> {
    if turn_uid.is_empty() {
        return None;
    }
    let texts = span_texts(content, spans)?;
    let hits: Vec<usize> = spans
        .iter()
        .enumerate()
        .filter(|(_, s)| s.uid.as_deref() == Some(turn_uid))
        .map(|(i, _)| i)
        .collect();
    if hits.len() != 1 {
        return None;
    }
    let target = hits[0];
    let mut kept_texts = Vec::with_capacity(spans.len());
    let mut kept_spans = Vec::with_capacity(spans.len());
    for (i, (span, text)) in spans.iter().zip(texts).enumerate() {
        let piece = if i == target { replacement } else { text };
        if !piece.is_empty() {
            kept_texts.push(piece);
            kept_spans.push(TurnSpan {
                uid: span.uid.clone(),
                len: piece.len(),
            });
        }
    }
    Some((kept_texts.join("\n\n"), kept_spans))
}

// =============================================================================
// session_rules/{legacy_local, local_create, replay_blocks, state_compat}.py
// =============================================================================

/// Normalize a legacy local creation source label into `(source, created_source)`.
/// Interactive surfaces (`cli`, `tui`, `gui`, `acp`) store `source = "local"` and keep
/// their provenance in `created_source` (`gui` -> `desktop`).
pub fn normalize_local_create_source(label: &str) -> (&'static str, Option<&str>) {
    match label {
        "cli" => ("local", Some("cli")),
        "tui" => ("local", Some("tui")),
        "gui" | "desktop" => ("local", Some("desktop")),
        "acp" => ("local", Some("acp")),
        "tool" => ("tool", Some("tool")),
        "oneshot" => ("oneshot", Some("oneshot")),
        "local" | "" => ("local", None),
        other => ("local", Some(other)),
    }
}

/// Canonical replay block projected for UI/transcript consumers (`replay_blocks.py`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayBlock {
    pub id: i64,
    pub role: String,
    pub content: String,
    pub display_kind: Option<String>,
    pub timestamp: i64,
    pub is_compacted: bool,
}

/// Legacy compatibility check for pre-v35 `state.db` rows (`state_compat.py`).
pub fn effective_session_activity(last_activity_at: Option<f64>, started_at: f64) -> f64 {
    last_activity_at.unwrap_or(started_at)
}
