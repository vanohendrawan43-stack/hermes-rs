//! Port 1:1 of the 6 Fase-8A `session_rules/` modules:
//! - `session_rules/api_payloads.py`
//! - `session_rules/hosted_attachments.py`
//! - `session_rules/hosted_rooms.py`
//! - `session_rules/hosted_tasks.py`
//! - `session_rules/route_entries.py` (re-exported from `crate::session`)
//! - `session_rules/user_provenance.py`

use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

// Re-export `route_entries.py` symbols implemented in `crate::session`.
pub use crate::session::{
    Platform, SessionEntry, SessionSource, build_session_key, is_path_unsafe,
    profile_from_session_key_namespace, session_key_namespace,
};

// =============================================================================
// 1. session_rules/api_payloads.py
// =============================================================================

pub const RETAINED_PREFIX: &str = "hermes-retained:";
pub const AUDIO_OMITTED_TEXT: &str = "[audio omitted: not kept after the request settled]";

pub fn mime_extension(mime: &str) -> Option<&'static str> {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => Some(".png"),
        "image/jpeg" => Some(".jpg"),
        "image/gif" => Some(".gif"),
        "image/webp" => Some(".webp"),
        _ => None,
    }
}

/// Decode a committable `data:image/...;base64,<payload>` URL into `(mime, bytes)`.
pub fn data_url_bytes(url: &str) -> Option<(String, Vec<u8>)> {
    if !url.to_ascii_lowercase().starts_with("data:") {
        return None;
    }
    let (header, encoded) = url.split_once(',')?;
    if !header.to_ascii_lowercase().contains(";base64") {
        return None;
    }
    let mime = header[5..].split(';').next()?.trim().to_ascii_lowercase();
    mime_extension(&mime)?;
    let bytes = BASE64_STD.decode(encoded.trim()).ok()?;
    Some((mime, bytes))
}

fn compact_content_images(content: &Value, media: &[Value]) -> Option<Value> {
    let parts = content.as_array()?;
    if media.is_empty() {
        return None;
    }
    let mut digests = media
        .iter()
        .filter_map(|m| m.get("sha256").and_then(Value::as_str));
    let mut out = Vec::with_capacity(parts.len());
    let mut changed = false;
    for part in parts {
        let mut p = part.clone();
        if part.get("type").and_then(Value::as_str) == Some("image_url")
            && let Some(url) = part
                .get("image_url")
                .and_then(|iu| iu.get("url"))
                .and_then(Value::as_str)
            && let Some((_, decoded)) = data_url_bytes(url)
            && let Some(expected_sha) = digests.next()
        {
            let actual_sha = hex::encode(Sha256::digest(&decoded));
            if actual_sha == expected_sha
                && let Some(iu_obj) = p.get_mut("image_url").and_then(Value::as_object_mut)
            {
                iu_obj.insert(
                    "url".to_string(),
                    json!(format!("{RETAINED_PREFIX}{expected_sha}")),
                );
                changed = true;
            }
        }
        out.push(p);
    }
    if changed {
        Some(Value::Array(out))
    } else {
        None
    }
}

fn strip_input_audio(content: &Value) -> Option<Value> {
    let parts = content.as_array()?;
    let has_audio = parts
        .iter()
        .any(|p| p.get("type").and_then(Value::as_str) == Some("input_audio"));
    if !has_audio {
        return None;
    }
    let replaced: Vec<Value> = parts
        .iter()
        .map(|p| {
            if p.get("type").and_then(Value::as_str) == Some("input_audio") {
                json!({ "type": "text", "text": AUDIO_OMITTED_TEXT })
            } else {
                p.clone()
            }
        })
        .collect();
    Some(Value::Array(replaced))
}

/// True if an API admission payload holds any inline `input_audio` part.
pub fn carries_audio(payload: &Value) -> bool {
    if payload.get("text").and_then(strip_input_audio).is_some() {
        return true;
    }
    if let Some(hist) = payload
        .get("api_turn_v1")
        .and_then(|d| d.get("history"))
        .and_then(Value::as_array)
    {
        for m in hist {
            if m.get("content").and_then(strip_input_audio).is_some()
                || m.get("api_content").and_then(strip_input_audio).is_some()
            {
                return true;
            }
        }
    }
    false
}

/// Replace inline `input_audio` in every message of `history` with `AUDIO_OMITTED`.
pub fn history_without_audio(history: &[Value]) -> Vec<Value> {
    history
        .iter()
        .map(|m| {
            let mut cloned = m.clone();
            if let Some(obj) = cloned.as_object_mut() {
                for key in ["content", "api_content"] {
                    if let Some(stripped) = obj.get(key).and_then(strip_input_audio) {
                        obj.insert(key.to_string(), stripped);
                    }
                }
            }
            cloned
        })
        .collect()
}

/// Compact a terminal API admission payload (`api_payloads.py::compacted_api_payload`).
pub fn compacted_api_payload(payload: &Value, request_id: &str) -> Option<Value> {
    let data = payload.get("api_turn_v1")?.as_object()?;
    let media = data
        .get("media")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let orig_text = payload.get("text").unwrap_or(&Value::Null);
    let img_compacted = compact_content_images(orig_text, media);
    let base_text = img_compacted.as_ref().unwrap_or(orig_text);
    let audio_compacted = strip_input_audio(base_text);
    let new_text = audio_compacted.or(img_compacted);

    let history = data.get("history").and_then(Value::as_array);
    let drop_history = history.is_some() && !request_id.starts_with("responses:");
    let new_history = if drop_history {
        None
    } else if let Some(h) = history {
        let stripped = history_without_audio(h);
        if stripped != *h {
            Some(Value::Array(stripped))
        } else {
            None
        }
    } else {
        None
    };

    if new_text.is_none() && !drop_history && new_history.is_none() {
        return None;
    }

    let mut out = payload.as_object()?.clone();
    if let Some(t) = new_text {
        out.insert("text".to_string(), t);
    }
    let mut new_data = data.clone();
    if drop_history {
        new_data.insert("history".to_string(), Value::Null);
    } else if let Some(h) = new_history {
        new_data.insert("history".to_string(), h);
    }
    out.insert("api_turn_v1".to_string(), Value::Object(new_data));
    Some(Value::Object(out))
}

// =============================================================================
// 2. session_rules/hosted_attachments.py
// =============================================================================

pub const MAX_ATTACHMENTS_PER_MESSAGE: usize = 8;
pub const MAX_ATTACHMENT_BYTES: u64 = 15_000_000;
pub const MAX_MESSAGE_ATTACHMENT_BYTES: u64 = 25_000_000;
pub const MAX_TASK_ATTACHMENTS: usize = 16;
pub const MAX_TASK_ATTACHMENT_BYTES: u64 = 50_000_000;
pub const MAX_ATTACHMENT_NAME_CHARS: usize = 255;
pub const MAX_ATTACHMENT_MIME_CHARS: usize = 127;

static ATTACHMENT_ID_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"^att_[0-9a-f]{32}$").expect("valid ATTACHMENT_ID_RE")
});
static MIME_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"^[A-Za-z0-9][A-Za-z0-9!#$&^_.+-]*/[A-Za-z0-9][A-Za-z0-9!#$&^_.+-]*$")
        .expect("valid MIME_RE")
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentManifestEntry {
    pub attachment_id: String,
    pub kind: String,
    pub name: String,
    pub size: u64,
    pub mime: String,
}

pub fn validate_attachment_manifest_entry(
    value: &Value,
) -> Result<AttachmentManifestEntry, String> {
    let obj = value
        .as_object()
        .ok_or_else(|| "each attachment manifest entry must be an object".to_string())?;
    let expected: HashSet<&str> = ["attachment_id", "kind", "name", "size", "mime"]
        .into_iter()
        .collect();
    let keys: HashSet<&str> = obj.keys().map(String::as_str).collect();
    if keys != expected {
        return Err("attachment manifest entry has missing or unknown fields".to_string());
    }
    let attachment_id = obj["attachment_id"]
        .as_str()
        .filter(|s| ATTACHMENT_ID_RE.is_match(s))
        .ok_or_else(|| "invalid attachment_id".to_string())?
        .to_string();
    let kind = obj["kind"]
        .as_str()
        .filter(|k| matches!(*k, "image" | "pdf" | "file"))
        .ok_or_else(|| "attachment kind must be image, pdf, or file".to_string())?
        .to_string();
    let name = obj["name"]
        .as_str()
        .map(str::trim)
        .filter(|n| {
            !n.is_empty()
                && n.chars().count() <= MAX_ATTACHMENT_NAME_CHARS
                && *n != "."
                && *n != ".."
                && !n.contains(['/', '\\', '\0', '\n', '\r'])
        })
        .ok_or_else(|| "attachment name must be a bounded basename".to_string())?
        .to_string();
    let size = obj["size"]
        .as_u64()
        .filter(|&sz| sz > 0 && sz <= MAX_ATTACHMENT_BYTES)
        .ok_or_else(|| "attachment size is outside the per-file limit".to_string())?;
    let mime = obj["mime"]
        .as_str()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|m| !m.is_empty() && m.len() <= MAX_ATTACHMENT_MIME_CHARS && MIME_RE.is_match(m))
        .ok_or_else(|| "attachment mime is invalid".to_string())?;
    if kind == "image" && !mime.starts_with("image/") {
        return Err("image attachments require an image MIME type".to_string());
    }
    if kind == "pdf" && mime != "application/pdf" {
        return Err("PDF attachments require application/pdf".to_string());
    }
    Ok(AttachmentManifestEntry {
        attachment_id,
        kind,
        name,
        size,
        mime,
    })
}

pub fn validate_task_manifest(items: &[Value]) -> Result<Vec<AttachmentManifestEntry>, String> {
    if items.len() > MAX_TASK_ATTACHMENTS {
        return Err("task attachment count exceeded".to_string());
    }
    let mut out = Vec::with_capacity(items.len());
    let mut total_bytes = 0u64;
    for item in items {
        let entry = validate_attachment_manifest_entry(item)?;
        total_bytes = total_bytes.saturating_add(entry.size);
        if total_bytes > MAX_TASK_ATTACHMENT_BYTES {
            return Err("task total attachment bytes exceeded".to_string());
        }
        out.push(entry);
    }
    Ok(out)
}

// =============================================================================
// 3. session_rules/hosted_rooms.py
// =============================================================================

pub const HOSTED_ROOM_PROTOCOL_VERSION: u32 = 2;
pub const MAX_IDENTIFIER_CHARS: usize = 128;
pub const MAX_ACTIVE_ROOMS: usize = 256;
pub const MAX_MEMBERS_PER_ROOM: usize = 128;

static IDENTIFIER_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:-]*$").expect("valid IDENTIFIER_RE")
});

pub fn validate_identifier(raw: &str, label: &str, max_chars: usize) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max_chars || !IDENTIFIER_RE.is_match(trimmed) {
        return Err(format!("invalid {label}"));
    }
    Ok(trimmed.to_string())
}

/// Canonical sorted-key, separator-free JSON (`hosted_rooms.py::compact_json`).
pub fn compact_json(value: &Value) -> String {
    fn sort_value(v: &Value) -> Value {
        match v {
            Value::Object(map) => {
                let sorted: BTreeMap<String, Value> = map
                    .iter()
                    .map(|(k, val)| (k.clone(), sort_value(val)))
                    .collect();
                let mut m = Map::new();
                for (k, val) in sorted {
                    m.insert(k, val);
                }
                Value::Object(m)
            }
            Value::Array(arr) => Value::Array(arr.iter().map(sort_value).collect()),
            other => other.clone(),
        }
    }
    serde_json::to_string(&sort_value(value)).unwrap_or_default()
}

// =============================================================================
// 4. session_rules/hosted_tasks.py
// =============================================================================

pub const MAX_PROMPT_BYTES: usize = 128 * 1024;
pub const MAX_TASK_INPUT_EVENTS: usize = 128;

pub fn validate_task_input(value: &Value) -> Result<Value, String> {
    let obj = value
        .as_object()
        .ok_or_else(|| "invalid task input context".to_string())?;
    if obj.len() != 2 || !obj.contains_key("watermark") || !obj.contains_key("event_seqs") {
        return Err("invalid task input context".to_string());
    }
    let watermark = obj["watermark"]
        .as_i64()
        .filter(|&w| w >= 0)
        .ok_or_else(|| "invalid task input watermark".to_string())?;
    let seqs = obj["event_seqs"]
        .as_array()
        .filter(|s| !s.is_empty() && s.len() <= MAX_TASK_INPUT_EVENTS)
        .ok_or_else(|| "task input context exceeded its bound".to_string())?;
    let mut prev = watermark;
    let mut out_seqs = Vec::with_capacity(seqs.len());
    for s in seqs {
        let seq = s.as_i64().filter(|&v| v > prev).ok_or_else(|| {
            "task input sequences must be increasing after the watermark".to_string()
        })?;
        prev = seq;
        out_seqs.push(json!(seq));
    }
    Ok(json!({ "watermark": watermark, "event_seqs": out_seqs }))
}

/// Normalize a hosted driver task payload, returning `(normalized, canonical_json, sha256_hex)`.
pub fn normalize_task_payload(value: &Value) -> Result<(Value, String, String), String> {
    let obj = value
        .as_object()
        .ok_or_else(|| "payload must be an object".to_string())?;
    let allowed: HashSet<&str> = [
        "target_profile",
        "prompt",
        "source_event_seq",
        "target_member_id",
        "input_context",
        "attachments",
        "lead_routing",
    ]
    .into_iter()
    .collect();
    for k in obj.keys() {
        if !allowed.contains(k.as_str()) {
            return Err(format!("unknown payload field: {k}"));
        }
    }
    let target_profile = validate_identifier(
        obj.get("target_profile")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing target_profile".to_string())?,
        "target_profile",
        MAX_IDENTIFIER_CHARS,
    )?;
    let prompt = obj
        .get("prompt")
        .and_then(Value::as_str)
        .filter(|p| !p.trim().is_empty() && p.len() <= MAX_PROMPT_BYTES)
        .ok_or_else(|| "prompt must be non-empty and within MAX_PROMPT_BYTES".to_string())?;
    let source_event_seq = obj
        .get("source_event_seq")
        .and_then(Value::as_i64)
        .filter(|&s| s >= 1)
        .ok_or_else(|| "source_event_seq must be a positive integer".to_string())?;

    let mut normalized = Map::new();
    normalized.insert("target_profile".to_string(), json!(target_profile));
    normalized.insert("prompt".to_string(), json!(prompt));
    normalized.insert("source_event_seq".to_string(), json!(source_event_seq));

    if let Some(ic) = obj.get("input_context") {
        normalized.insert("input_context".to_string(), validate_task_input(ic)?);
    }
    if let Some(mid) = obj.get("target_member_id") {
        let valid = validate_identifier(
            mid.as_str().unwrap_or(""),
            "target_member_id",
            MAX_IDENTIFIER_CHARS,
        )?;
        normalized.insert("target_member_id".to_string(), json!(valid));
    }
    if let Some(lr) = obj.get("lead_routing") {
        if lr.as_bool() != Some(true) {
            return Err("lead_routing must be true when present".to_string());
        }
        normalized.insert("lead_routing".to_string(), json!(true));
    }

    let val = Value::Object(normalized);
    let encoded = compact_json(&val);
    let digest = hex::encode(Sha256::digest(encoded.as_bytes()));
    Ok((val, encoded, digest))
}

// =============================================================================
// 5. session_rules/user_provenance.py
// =============================================================================

pub const MERGED_TURN_PREFIX: &str = "_merged_turn_prefix";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRowProvenance {
    pub is_synthetic: bool,
    pub human_text: String,
    pub has_merged_human: bool,
}

/// Authoritative producer provenance tag (`"user" | "notice" | "legacy"`).
pub fn row_provenance_tag(message: &Value) -> &'static str {
    let presentation = message
        .get("display_metadata")
        .and_then(|m| m.get("presentation"))
        .and_then(Value::as_str);
    if presentation == Some("user") {
        return "user";
    }
    let kind = message.get("display_kind").and_then(Value::as_str);
    if presentation == Some("notice")
        || matches!(
            kind,
            Some("system_notice" | "model_switch" | "todo_injection" | "delegation_result")
        )
    {
        return "notice";
    }
    "legacy"
}

pub fn is_delegation_text(text: &str) -> bool {
    text.trim_start().starts_with("[ASYNC DELEGATION")
}

/// True if two adjacent user rows may be folded without absorbing producer notices.
pub fn can_fold_user_sources(left: &Value, right: &Value) -> bool {
    for row in [left, right] {
        let tag = row_provenance_tag(row);
        if tag == "notice" {
            return false;
        }
        let text = row
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if is_delegation_text(text)
            || text.starts_with("Cronjob Response: ")
            || text.starts_with("[System: The active model for this chat has changed to ")
        {
            return false;
        }
    }
    true
}

/// Reconcile display identity when a display-marker row precedes and merges with a plain user row.
pub fn reconcile_merged_display_identity(
    target: &mut Value,
    absorbed: &Value,
    db_persisted_marker: &str,
) {
    let Some(t_obj) = target.as_object_mut() else {
        return;
    };
    let target_has_kind = t_obj
        .get("display_kind")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    let absorbed_has_kind = absorbed
        .get("display_kind")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());

    if target_has_kind && !absorbed_has_kind {
        let marker_row_id = t_obj.get("_row_id").and_then(Value::as_i64);
        t_obj.remove("display_kind");
        if let Some(new_id) = absorbed.get("_row_id").and_then(Value::as_i64) {
            if let Some(old_id) = marker_row_id {
                let arr = t_obj
                    .entry("_absorbed_row_ids".to_string())
                    .or_insert_with(|| Value::Array(Vec::new()));
                if let Some(vec) = arr.as_array_mut()
                    && !vec.iter().any(|v| v.as_i64() == Some(old_id))
                {
                    vec.push(json!(old_id));
                }
            }
            t_obj.insert("_row_id".to_string(), json!(new_id));
        }
        t_obj.remove(db_persisted_marker);
    }
}

/// Extract constituent texts of a merged user row if recorded via `_merged_turn_prefix`.
pub fn merged_text_constituents(message: &Value, content: &str) -> Option<Vec<String>> {
    let prefix = message.get(MERGED_TURN_PREFIX).and_then(Value::as_str)?;
    if prefix.is_empty() {
        return None;
    }
    let sep = format!("{prefix}\n\n");
    let rest = content.strip_prefix(&sep)?;
    Some(vec![prefix.to_string(), rest.to_string()])
}
