//! Port 1:1 of `./reference/hermes-agent/session_rules/imports.py`:
//! `validate_import_payload` enforcing field tables, signed 64-bit integer bounds,
//! finite JSON number checks, and per-session/total size & message caps.

use serde_json::Value;

pub const IMPORT_MAX_MESSAGES_PER_SESSION: usize = 20_000;
pub const IMPORT_MAX_TOTAL_MESSAGES: usize = 100_000;
pub const IMPORT_MAX_SESSION_BYTES: usize = 16 * 1024 * 1024;
pub const IMPORT_MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;
pub const IMPORT_INT_MIN: i64 = i64::MIN;
pub const IMPORT_INT_MAX: i64 = i64::MAX;

pub const IMPORT_SESSION_TEXT_FIELDS: &[&str] = &[
    "source",
    "user_id",
    "model",
    "system_prompt",
    "end_reason",
    "cwd",
    "git_branch",
    "git_repo_root",
    "billing_provider",
    "billing_base_url",
    "billing_mode",
    "cost_status",
    "cost_source",
    "pricing_version",
    "title",
    "project_id",
];

pub const IMPORT_MESSAGE_TEXT_FIELDS: &[&str] = &[
    "tool_call_id",
    "tool_name",
    "effect_disposition",
    "finish_reason",
    "reasoning",
    "reasoning_content",
    "platform_message_id",
    "message_id",
];

pub const IMPORT_INT_FIELDS: &[&str] = &[
    "input_tokens",
    "output_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
    "reasoning_tokens",
    "api_call_count",
];

pub const IMPORT_FLOAT_FIELDS: &[&str] = &["ended_at", "estimated_cost_usd", "actual_cost_usd"];

#[derive(Debug, Clone, PartialEq)]
pub struct ImportValidationResult {
    pub accepted: Vec<Value>,
    pub rejected: Vec<(usize, String)>,
}

/// Validate a batch of session import JSON objects against Hermes import rules.
pub fn validate_import_payload(sessions: &[Value]) -> ImportValidationResult {
    let mut accepted = Vec::new();
    let mut rejected = Vec::new();
    let mut total_messages = 0usize;
    let mut total_bytes = 0usize;

    for (idx, sess) in sessions.iter().enumerate() {
        let Some(obj) = sess.as_object() else {
            rejected.push((idx, "session entry must be a JSON object".to_string()));
            continue;
        };
        let encoded_len = serde_json::to_string(sess).map(|s| s.len()).unwrap_or(0);
        if encoded_len > IMPORT_MAX_SESSION_BYTES {
            rejected.push((
                idx,
                format!("session exceeds {IMPORT_MAX_SESSION_BYTES} bytes"),
            ));
            continue;
        }
        if total_bytes + encoded_len > IMPORT_MAX_TOTAL_BYTES {
            rejected.push((
                idx,
                format!("import exceeds {IMPORT_MAX_TOTAL_BYTES} total bytes"),
            ));
            continue;
        }

        let Some(id) = obj
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        else {
            rejected.push((idx, "session missing non-empty string `id`".to_string()));
            continue;
        };
        let _ = id;

        // Validate text fields.
        let mut field_err = None;
        for &f in IMPORT_SESSION_TEXT_FIELDS {
            if let Some(v) = obj.get(f)
                && !v.is_null()
                && !v.is_string()
            {
                field_err = Some(format!("{f} must be a string"));
                break;
            }
        }
        if let Some(err) = field_err {
            rejected.push((idx, err));
            continue;
        }

        // Validate signed 64-bit integer fields.
        for &f in IMPORT_INT_FIELDS {
            if let Some(v) = obj.get(f)
                && !v.is_null()
                && v.as_i64().is_none()
            {
                field_err = Some(format!("{f} must be a signed 64-bit integer"));
                break;
            }
        }
        if let Some(err) = field_err {
            rejected.push((idx, err));
            continue;
        }

        // Validate finite float fields.
        for &f in IMPORT_FLOAT_FIELDS {
            if let Some(v) = obj.get(f)
                && !v.is_null()
                && v.as_f64().is_none_or(|x| !x.is_finite())
            {
                field_err = Some(format!("{f} must be a finite number"));
                break;
            }
        }
        if let Some(err) = field_err {
            rejected.push((idx, err));
            continue;
        }

        // Validate messages array if present.
        if let Some(msgs) = obj.get("messages") {
            let Some(arr) = msgs.as_array() else {
                rejected.push((idx, "messages must be an array".to_string()));
                continue;
            };
            if arr.len() > IMPORT_MAX_MESSAGES_PER_SESSION {
                rejected.push((
                    idx,
                    format!("session exceeds {IMPORT_MAX_MESSAGES_PER_SESSION} messages"),
                ));
                continue;
            }
            if total_messages + arr.len() > IMPORT_MAX_TOTAL_MESSAGES {
                rejected.push((
                    idx,
                    format!("import exceeds {IMPORT_MAX_TOTAL_MESSAGES} total messages"),
                ));
                continue;
            }
            for (m_idx, m) in arr.iter().enumerate() {
                let Some(mobj) = m.as_object() else {
                    field_err = Some(format!("messages[{m_idx}] must be an object"));
                    break;
                };
                if mobj
                    .get("role")
                    .and_then(Value::as_str)
                    .is_none_or(|r| r.trim().is_empty())
                {
                    field_err = Some(format!("messages[{m_idx}].role must be a non-empty string"));
                    break;
                }
                for &mf in IMPORT_MESSAGE_TEXT_FIELDS {
                    if let Some(v) = mobj.get(mf)
                        && !v.is_null()
                        && !v.is_string()
                    {
                        field_err = Some(format!("messages[{m_idx}].{mf} must be a string"));
                        break;
                    }
                }
                if field_err.is_some() {
                    break;
                }
            }
            if let Some(err) = field_err {
                rejected.push((idx, err));
                continue;
            }
            total_messages += arr.len();
        }

        total_bytes += encoded_len;
        accepted.push(sess.clone());
    }

    ImportValidationResult { accepted, rejected }
}
