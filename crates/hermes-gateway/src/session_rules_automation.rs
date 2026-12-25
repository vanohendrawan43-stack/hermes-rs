//! Port 1:1 of `./reference/hermes-agent/session_rules/automation.py`:
//! `GoalContract`, `GoalGate`, `GoalState`, `goal_round_key`, `HeartbeatState`, `LoopState`,
//! `automation_descriptor`, `process_completion_identity`, `encode_completion_identity`,
//! `admits_identity`, and `folded_payload`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const DEFAULT_MAX_TURNS: u32 = 250;
pub const DEFAULT_GATE_TIMEOUT_SECONDS: u64 = 300;
pub const DEFAULT_GATE_MAX_RETRIES: u32 = 3;
pub const DEFAULT_MAX_TICKS: u32 = 100;
pub const FOLDED_COMPLETION_TEXT: &str = "[folded into a later completion batch]";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalContract {
    #[serde(default)]
    pub outcome: String,
    #[serde(default)]
    pub verification: String,
    #[serde(default)]
    pub constraints: String,
    #[serde(default)]
    pub boundaries: String,
    #[serde(default)]
    pub stop_when: String,
}

impl GoalContract {
    pub fn is_empty(&self) -> bool {
        self.outcome.trim().is_empty()
            && self.verification.trim().is_empty()
            && self.constraints.trim().is_empty()
            && self.boundaries.trim().is_empty()
            && self.stop_when.trim().is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalGate {
    pub command: String,
    #[serde(default = "default_gate_timeout")]
    pub timeout_seconds: u64,
    #[serde(default = "default_gate_retries")]
    pub max_retries: u32,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub last_exit_code: Option<i32>,
    #[serde(default)]
    pub last_output_tail: String,
    #[serde(default)]
    pub frozen: BTreeMap<String, String>,
}

fn default_gate_timeout() -> u64 {
    DEFAULT_GATE_TIMEOUT_SECONDS
}
fn default_gate_retries() -> u32 {
    DEFAULT_GATE_MAX_RETRIES
}
fn default_active() -> String {
    "active".to_string()
}
fn default_max_turns() -> u32 {
    DEFAULT_MAX_TURNS
}
fn default_mode() -> String {
    "interval".to_string()
}
fn default_max_ticks() -> u32 {
    DEFAULT_MAX_TICKS
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoalState {
    pub goal: String,
    #[serde(default = "default_active")]
    pub status: String,
    #[serde(default)]
    pub turns_used: u32,
    #[serde(default = "default_max_turns")]
    pub max_turns: u32,
    #[serde(default)]
    pub created_at: f64,
    #[serde(default)]
    pub last_turn_at: f64,
    #[serde(default)]
    pub last_verdict: Option<String>,
    #[serde(default)]
    pub last_reason: Option<String>,
    #[serde(default)]
    pub paused_reason: Option<String>,
    #[serde(default)]
    pub consecutive_parse_failures: u32,
    #[serde(default)]
    pub consecutive_transport_failures: u32,
    #[serde(default)]
    pub subgoals: Vec<String>,
    #[serde(default)]
    pub waiting_on_pid: Option<u32>,
    #[serde(default)]
    pub waiting_on_session: Option<String>,
    #[serde(default)]
    pub waiting_until: f64,
    #[serde(default)]
    pub waiting_on_delegations: u32,
    #[serde(default)]
    pub waiting_reason: Option<String>,
    #[serde(default)]
    pub waiting_since: f64,
    #[serde(default)]
    pub contract: GoalContract,
    #[serde(default)]
    pub gates: Vec<GoalGate>,
    #[serde(default)]
    pub round: u32,
    #[serde(default)]
    pub resumed_at: f64,
    #[serde(default)]
    pub edited_round_key: String,
}

impl GoalState {
    pub fn to_json(&self) -> Result<String, String> {
        serde_json::to_string(self).map_err(|e| e.to_string())
    }

    pub fn from_json(raw: &str) -> Result<Self, String> {
        serde_json::from_str(raw).map_err(|e| e.to_string())
    }
}

/// 16-char hex digest identifying a goal round without leaking goal text into admission IDs.
pub fn goal_round_key(state: &GoalState) -> String {
    if !state.edited_round_key.is_empty() {
        return state.edited_round_key.clone();
    }
    let ident = json!([state.created_at, state.goal, state.round]);
    let digest = Sha256::digest(ident.to_string().as_bytes());
    hex::encode(digest)[..16].to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeartbeatState {
    pub prompt: String,
    pub interval_seconds: u64,
    #[serde(default = "default_active")]
    pub status: String,
    #[serde(default)]
    pub created_at: f64,
    #[serde(default)]
    pub last_fired_at: f64,
    #[serde(default)]
    pub fire_count: u64,
}

impl HeartbeatState {
    pub fn to_json(&self) -> Result<String, String> {
        serde_json::to_string(self).map_err(|e| e.to_string())
    }

    pub fn from_json(raw: &str) -> Result<Self, String> {
        serde_json::from_str(raw).map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoopState {
    pub prompt: String,
    #[serde(default = "default_active")]
    pub status: String,
    #[serde(default = "default_mode")]
    pub mode: String,
    #[serde(default)]
    pub interval_seconds: f64,
    #[serde(default)]
    pub current_delay: f64,
    #[serde(default)]
    pub times: u32,
    #[serde(default)]
    pub until: String,
    #[serde(default = "default_max_ticks")]
    pub max_ticks: u32,
    #[serde(default)]
    pub ticks_fired: u32,
    #[serde(default)]
    pub created_at: f64,
    #[serde(default)]
    pub last_fired_at: f64,
    #[serde(default)]
    pub next_due_at: f64,
    #[serde(default)]
    pub awaiting_response: bool,
    #[serde(default)]
    pub last_response_digest: String,
    #[serde(default)]
    pub paused_reason: Option<String>,
    #[serde(default)]
    pub last_stop_reason: Option<String>,
    #[serde(default)]
    pub route: BTreeMap<String, String>,
    #[serde(default)]
    pub queued_turn: String,
    #[serde(default)]
    pub quiet: bool,
}

impl LoopState {
    pub fn to_json(&self) -> Result<String, String> {
        serde_json::to_string(self).map_err(|e| e.to_string())
    }

    pub fn from_json(raw: &str) -> Result<Self, String> {
        serde_json::from_str(raw).map_err(|e| e.to_string())
    }
}

/// Extract the automation descriptor from a local or native-text admission payload.
pub fn automation_descriptor(payload: &Value) -> Option<&Value> {
    let obj = payload.as_object()?;
    if let Some(local) = obj.get("local_automation_v1").filter(|v| v.is_object()) {
        return Some(local);
    }
    obj.get("native_text_v1")
        .and_then(Value::as_object)
        .and_then(|n| n.get("automation"))
        .filter(|v| v.is_object())
}

/// Build the canonical JSON-encoded completion identity `["completion","<pid>",<started_at>]`.
pub fn encode_completion_identity(process_id: &str, started_at: Value) -> Option<String> {
    if process_id.is_empty() || started_at.is_null() {
        return None;
    }
    serde_json::to_string(&json!(["completion", process_id, started_at])).ok()
}

/// True if `payload`'s automation descriptor admits `identity`.
pub fn admits_identity(payload: &Value, identity: &str) -> bool {
    let Some(desc) = automation_descriptor(payload).and_then(Value::as_object) else {
        return false;
    };
    if let Some(identities) = desc.get("identities") {
        return identities
            .as_array()
            .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(identity)));
    }
    desc.get("identity").and_then(Value::as_str) == Some(identity)
}

/// Rewrite a completion payload folded into a later batch (`automation.py::folded_payload`).
pub fn folded_payload(payload: &Value) -> Value {
    let mut cloned = payload.clone();
    if let Some(obj) = cloned.as_object_mut() {
        obj.insert("text".to_string(), json!(FOLDED_COMPLETION_TEXT));
        if let Some(local) = obj
            .get_mut("local_automation_v1")
            .and_then(Value::as_object_mut)
        {
            local.remove("identities");
        } else if let Some(auto) = obj
            .get_mut("native_text_v1")
            .and_then(Value::as_object_mut)
            .and_then(|n| n.get_mut("automation"))
            .and_then(Value::as_object_mut)
        {
            auto.remove("identities");
        }
    }
    cloned
}
