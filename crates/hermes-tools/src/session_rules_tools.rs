//! Port 1:1 of the 4 Fase-6D `session_rules/` modules:
//! - `session_rules/media.py`
//! - `session_rules/onboarding_first_tasks.py`
//! - `session_rules/onboarding_flow.py`
//! - `session_rules/voice_transcripts.py`

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

// =============================================================================
// 1. session_rules/media.py
// =============================================================================

pub const HOSTED_DOCUMENT_LINE: &str = "\n[Shared attachment] file: ";
pub const SPILLOVER_SUBDIR: &str = "cache/spillover";
pub const PRUNED_SUBDIR: &str = "cache/pruned";
pub const ARCHIVE_POINTER_MARKERS: &[&str] = &["spillover", "cache/pruned/"];

static API_IMAGE_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"^api_[0-9a-f]{32}\.(png|jpg|gif|webp)$").expect("valid API_IMAGE_RE")
});
static SHA256_NAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"^[0-9a-f]{64}$").expect("valid SHA256_NAME_RE")
});
static SPILLOVER_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"spillover(?:/|\\+)([A-Za-z0-9_.-]+)").expect("valid SPILLOVER_RE")
});
static PRUNED_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"cache/pruned/([A-Za-z0-9_.-]+)").expect("valid PRUNED_RE")
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedDocRef {
    pub path: String,
    pub sha256: String,
}

/// Retained document references a hosted admission's prompt names (`[]` for other rows).
pub fn hosted_document_references(
    request_id: &str,
    payload: &Value,
    media_root: &Path,
) -> Vec<HostedDocRef> {
    if !request_id.starts_with("hosted:") {
        return Vec::new();
    }
    let Some(text) = payload.get("text").and_then(Value::as_str) else {
        return Vec::new();
    };
    let mut refs = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find(HOSTED_DOCUMENT_LINE) {
        let after = &rest[pos + HOSTED_DOCUMENT_LINE.len()..];
        let Some(nl) = after.find('\n') else {
            break;
        };
        let raw_path = &after[..nl];
        let p = Path::new(raw_path);
        if p.is_absolute()
            && let Some(parent) = p.parent()
            && let Some(grandparent) = parent.parent()
            && grandparent == media_root
            && let Some(sha) = parent.file_name().and_then(|s| s.to_str())
            && SHA256_NAME_RE.is_match(sha)
            && let Some(fname) = p.file_name().and_then(|s| s.to_str())
            && !API_IMAGE_RE.is_match(fname)
        {
            refs.push(HostedDocRef {
                path: raw_path.to_string(),
                sha256: sha.to_string(),
            });
        }
        rest = &after[nl + 1..];
    }
    refs
}

/// Extract all `cache/spillover/<name>` and `cache/pruned/<name>` archive refs from transcript texts.
pub fn archive_refs_in_text(texts: &[&str]) -> HashSet<String> {
    let mut refs = HashSet::new();
    for &t in texts {
        for cap in SPILLOVER_RE.captures_iter(t) {
            refs.insert(format!("{SPILLOVER_SUBDIR}/{}", &cap[1]));
        }
        for cap in PRUNED_RE.captures_iter(t) {
            refs.insert(format!("{PRUNED_SUBDIR}/{}", &cap[1]));
        }
    }
    refs
}

pub fn retirement_candidates_in_text(texts: &[&str]) -> HashSet<String> {
    let prefix = format!("{SPILLOVER_SUBDIR}/");
    archive_refs_in_text(texts)
        .into_iter()
        .map(|r| r.strip_prefix(&prefix).unwrap_or(&r).to_string())
        .collect()
}

pub fn spillover_names_in_text(texts: &[&str]) -> HashSet<String> {
    let prefix = format!("{SPILLOVER_SUBDIR}/");
    archive_refs_in_text(texts)
        .into_iter()
        .filter_map(|r| r.strip_prefix(&prefix).map(str::to_string))
        .collect()
}

// =============================================================================
// 2. session_rules/onboarding_first_tasks.py & onboarding_flow.py
// =============================================================================

pub const ONBOARDING_FIXED_TASK_ID: &str = "hermes";
pub const ONBOARDING_OWN_TASK_ID: &str = "own";
pub const ONBOARDING_MAX_PICKS: usize = 4;
pub const ONBOARDING_MAX_PLUGINS: usize = 5;
pub const ONBOARDING_CARD_TIMEOUT_SECS: u64 = 300;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnboardingFacts {
    pub os: String,
    #[serde(default)]
    pub arch: String,
    #[serde(default)]
    pub machine_kind: String,
    #[serde(default)]
    pub plugins: Vec<String>,
    #[serde(default = "default_true")]
    pub tours: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnboardingBeatState {
    pub phase: String,                   // onboarding | complete | skipped
    pub beats: BTreeMap<String, String>, // beat -> pending | shown | done | skipped
    pub picks: BTreeMap<String, Value>,
}

impl Default for OnboardingBeatState {
    fn default() -> Self {
        let mut beats = BTreeMap::new();
        for b in ["name", "layout", "tour", "plugins", "connectors", "build"] {
            beats.insert(b.to_string(), "pending".to_string());
        }
        Self {
            phase: "onboarding".to_string(),
            beats,
            picks: BTreeMap::new(),
        }
    }
}

/// Pure state transition for onboarding beats (`onboarding_flow.py::apply`).
pub fn apply_onboarding_event(
    mut state: OnboardingBeatState,
    beat: &str,
    event_kind: &str,
    answer: Option<Value>,
) -> OnboardingBeatState {
    match event_kind {
        "shown" => {
            state.beats.insert(beat.to_string(), "shown".to_string());
        }
        "answered" => {
            state.beats.insert(beat.to_string(), "done".to_string());
            if let Some(ans) = answer {
                state.picks.insert(beat.to_string(), ans);
            }
        }
        "skipped" => {
            state.beats.insert(beat.to_string(), "skipped".to_string());
        }
        "skip_all" => {
            state.phase = "skipped".to_string();
        }
        _ => {}
    }
    if state.phase == "onboarding" && state.beats.values().all(|s| s == "done" || s == "skipped") {
        state.phase = "complete".to_string();
    }
    state
}

/// Eligible first-task IDs for the onboarding build beat (`onboarding_first_tasks.py`).
pub fn eligible_first_tasks(
    facts: &OnboardingFacts,
    installed_plugins: &[String],
) -> Vec<&'static str> {
    let mut out = vec![ONBOARDING_FIXED_TASK_ID];
    if installed_plugins.iter().any(|p| p == "nvidia-app") {
        out.push("games");
    }
    if facts.os == "macos" {
        out.push("macos-automation");
    }
    out.push("workspace-summary");
    out
}

// =============================================================================
// 3. session_rules/voice_transcripts.py
// =============================================================================

pub const VOICE_TRANSCRIPT_METADATA_KEY: &str = "voice_live_transcript";
pub const VOICE_CONTEXT_LIMIT: usize = 6000;

/// Merge consecutive rolling voice windows with >= 2-line overlap deduplication
/// and tail-clamp to `VOICE_CONTEXT_LIMIT` characters.
pub fn merge_voice_windows(windows: &[&str]) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut previous = 0usize;
    for &w in windows {
        let new_lines: Vec<String> = w.trim().lines().map(str::to_string).collect();
        let max_k = previous.min(new_lines.len());
        let mut overlap = 0usize;
        for k in (2..=max_k).rev() {
            if lines.len() >= k && lines[lines.len() - k..] == new_lines[..k] {
                overlap = k;
                break;
            }
        }
        lines.extend_from_slice(&new_lines[overlap..]);
        previous = new_lines.len();
    }
    let joined = lines.join("\n");
    let chars: Vec<char> = joined.chars().collect();
    if chars.len() > VOICE_CONTEXT_LIMIT {
        chars[chars.len() - VOICE_CONTEXT_LIMIT..]
            .iter()
            .collect::<String>()
            .trim()
            .to_string()
    } else {
        joined.trim().to_string()
    }
}

/// Strip `voice_live_transcript` from a message's `display_metadata`.
pub fn without_voice_transcript(message: &Value) -> Value {
    let Some(obj) = message.as_object() else {
        return message.clone();
    };
    let Some(meta) = obj.get("display_metadata").and_then(Value::as_object) else {
        return message.clone();
    };
    if !meta.contains_key(VOICE_TRANSCRIPT_METADATA_KEY) {
        return message.clone();
    }
    let mut new_meta = Map::new();
    for (k, v) in meta {
        if k != VOICE_TRANSCRIPT_METADATA_KEY {
            new_meta.insert(k.clone(), v.clone());
        }
    }
    let mut cloned = obj.clone();
    cloned.insert("display_metadata".to_string(), Value::Object(new_meta));
    Value::Object(cloned)
}

/// Merge display metadata across queued envelopes, combining any `voice_live_transcript` windows.
pub fn merged_batch_display_metadata(envelopes: &[Value]) -> Option<Value> {
    let dicts: Vec<&Map<String, Value>> = envelopes
        .iter()
        .filter_map(Value::as_object)
        .filter(|m| !m.is_empty())
        .collect();
    if dicts.is_empty() {
        return None;
    }
    let spoken: Vec<&str> = dicts
        .iter()
        .filter_map(|m| m.get(VOICE_TRANSCRIPT_METADATA_KEY).and_then(Value::as_str))
        .collect();
    let stripped: Vec<Map<String, Value>> = dicts
        .iter()
        .map(|m| {
            m.iter()
                .filter(|(k, _)| k.as_str() != VOICE_TRANSCRIPT_METADATA_KEY)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect::<Map<String, Value>>()
        })
        .filter(|m| !m.is_empty())
        .collect();

    let mut merged = if !stripped.is_empty() && stripped.iter().all(|m| m == &stripped[0]) {
        stripped[0].clone()
    } else {
        Map::new()
    };
    if !spoken.is_empty() {
        merged.insert(
            VOICE_TRANSCRIPT_METADATA_KEY.to_string(),
            json!(merge_voice_windows(&spoken)),
        );
    }
    if merged.is_empty() {
        None
    } else {
        Some(Value::Object(merged))
    }
}
