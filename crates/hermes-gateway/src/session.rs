//! Gateway session identity, deterministic session key builder/parser,
//! allowlist authorization, and persisted routing index mirrored 1:1 from
//! `./reference/hermes-agent/gateway/session.py`, `gateway/authz_mixin.py`,
//! and `session_rules/route_entries.py`.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use hermes_memory::fs_utils::atomic_write_text;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::pairing::PairingStore;

/// All supported gateway messaging platforms (`session_rules/route_entries.py::Platform`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Local,
    Telegram,
    Discord,
    Whatsapp,
    WhatsappCloud,
    Slack,
    Signal,
    Mattermost,
    Matrix,
    Email,
    Sms,
    Dingtalk,
    ApiServer,
    Webhook,
    MsgraphWebhook,
    Feishu,
    Wecom,
    WecomCallback,
    Weixin,
    Bluebubbles,
    Qqbot,
    Yuanbao,
    Relay,
    Teams,
    GoogleChat,
    Irc,
    Line,
    Ntfy,
    A2a,
    Buzz,
    Photon,
    Raft,
    Simplex,
}

impl Platform {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Telegram => "telegram",
            Self::Discord => "discord",
            Self::Whatsapp => "whatsapp",
            Self::WhatsappCloud => "whatsapp_cloud",
            Self::Slack => "slack",
            Self::Signal => "signal",
            Self::Mattermost => "mattermost",
            Self::Matrix => "matrix",
            Self::Email => "email",
            Self::Sms => "sms",
            Self::Dingtalk => "dingtalk",
            Self::ApiServer => "api_server",
            Self::Webhook => "webhook",
            Self::MsgraphWebhook => "msgraph_webhook",
            Self::Feishu => "feishu",
            Self::Wecom => "wecom",
            Self::WecomCallback => "wecom_callback",
            Self::Weixin => "weixin",
            Self::Bluebubbles => "bluebubbles",
            Self::Qqbot => "qqbot",
            Self::Yuanbao => "yuanbao",
            Self::Relay => "relay",
            Self::Teams => "teams",
            Self::GoogleChat => "google_chat",
            Self::Irc => "irc",
            Self::Line => "line",
            Self::Ntfy => "ntfy",
            Self::A2a => "a2a",
            Self::Buzz => "buzz",
            Self::Photon => "photon",
            Self::Raft => "raft",
            Self::Simplex => "simplex",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "local" => Some(Self::Local),
            "telegram" => Some(Self::Telegram),
            "discord" => Some(Self::Discord),
            "whatsapp" => Some(Self::Whatsapp),
            "whatsapp_cloud" => Some(Self::WhatsappCloud),
            "slack" => Some(Self::Slack),
            "signal" => Some(Self::Signal),
            "mattermost" => Some(Self::Mattermost),
            "matrix" => Some(Self::Matrix),
            "email" => Some(Self::Email),
            "sms" => Some(Self::Sms),
            "dingtalk" => Some(Self::Dingtalk),
            "api_server" => Some(Self::ApiServer),
            "webhook" => Some(Self::Webhook),
            "msgraph_webhook" => Some(Self::MsgraphWebhook),
            "feishu" => Some(Self::Feishu),
            "wecom" => Some(Self::Wecom),
            "wecom_callback" => Some(Self::WecomCallback),
            "weixin" => Some(Self::Weixin),
            "bluebubbles" => Some(Self::Bluebubbles),
            "qqbot" => Some(Self::Qqbot),
            "yuanbao" => Some(Self::Yuanbao),
            "relay" => Some(Self::Relay),
            "teams" => Some(Self::Teams),
            "google_chat" => Some(Self::GoogleChat),
            "irc" => Some(Self::Irc),
            "line" => Some(Self::Line),
            "ntfy" => Some(Self::Ntfy),
            "a2a" => Some(Self::A2a),
            "buzz" => Some(Self::Buzz),
            "photon" => Some(Self::Photon),
            "raft" => Some(Self::Raft),
            "simplex" => Some(Self::Simplex),
            _ => None,
        }
    }
}

/// Deterministic 12-char hex hash of an identifier (PII redaction).
pub fn hash_id(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    hex::encode(digest)[..12].to_string()
}

pub fn hash_sender_id(value: &str) -> String {
    format!("user_{}", hash_id(value))
}

pub fn hash_chat_id(value: &str) -> String {
    if let Some((prefix, rest)) = value.split_once(':')
        && !prefix.is_empty()
    {
        return format!("{prefix}:{}", hash_id(rest));
    }
    hash_id(value)
}

/// CWE-22 path safety guard matching `route_entries.py::_is_path_unsafe`.
pub fn is_path_unsafe(value: &str, strict: bool) -> bool {
    if value.is_empty() {
        return false;
    }
    if value.contains("..") || (strict && (value.contains('/') || value.contains('\\'))) {
        return true;
    }
    if !strict && (value.starts_with('/') || value.starts_with('\\')) {
        return true;
    }
    let bytes = value.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Origin of a gateway message (`gateway/session.py::SessionSource`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSource {
    pub platform: Platform,
    pub chat_id: String,
    #[serde(default)]
    pub chat_name: Option<String>,
    #[serde(default = "default_chat_type")]
    pub chat_type: String,
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub user_name: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub chat_topic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id_alt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id_alt: Option<String>,
    #[serde(default)]
    pub is_bot: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guild_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_chat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(default)]
    pub role_authorized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default)]
    pub auto_thread_created: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_thread_initial_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prospective_thread_id: Option<String>,
    #[serde(default)]
    pub shared_session: bool,
    /// Wire-invisible trust signal: never deserialized from untrusted peers.
    #[serde(skip)]
    pub delivered_via_upstream_relay: bool,
    /// Wire-invisible detached route key.
    #[serde(skip)]
    pub detached_route: Option<String>,
}

fn default_chat_type() -> String {
    "dm".to_string()
}

impl SessionSource {
    pub fn new(platform: Platform, chat_id: impl Into<String>) -> Self {
        Self {
            platform,
            chat_id: chat_id.into(),
            chat_name: None,
            chat_type: "dm".to_string(),
            user_id: None,
            user_name: None,
            thread_id: None,
            chat_topic: None,
            user_id_alt: None,
            chat_id_alt: None,
            is_bot: false,
            scope_id: None,
            guild_id: None,
            parent_chat_id: None,
            message_id: None,
            role_authorized: false,
            profile: None,
            auto_thread_created: false,
            auto_thread_initial_name: None,
            prospective_thread_id: None,
            shared_session: false,
            delivered_via_upstream_relay: false,
            detached_route: None,
        }
    }

    pub fn effective_scope_id(&self) -> Option<&str> {
        self.scope_id.as_deref().or(self.guild_id.as_deref())
    }

    pub fn canonical_participant(&self) -> Option<&str> {
        self.user_id_alt.as_deref().or(self.user_id.as_deref())
    }

    pub fn description(&self) -> String {
        if self.platform == Platform::Local {
            return "CLI terminal".to_string();
        }
        let user = self
            .user_name
            .as_deref()
            .or(self.user_id.as_deref())
            .unwrap_or("user");
        let chat = self.chat_name.as_deref().unwrap_or(self.chat_id.as_str());
        let base = match self.chat_type.as_str() {
            "dm" => format!("DM with {user}"),
            "group" => format!("group: {chat}"),
            "channel" => format!("channel: {chat}"),
            _ => chat.to_string(),
        };
        if let Some(tid) = self.thread_id.as_deref() {
            format!("{base}, thread: {tid}")
        } else {
            base
        }
    }
}

/// `agent:<ns>` namespace prefix (`route_entries.py::_session_key_namespace`).
pub fn session_key_namespace(profile: Option<&str>) -> String {
    match profile {
        None | Some("") | Some("default") => "agent:main".to_string(),
        Some("main") => "agent:main~".to_string(),
        Some(other) => format!("agent:{other}"),
    }
}

/// Inverse of `session_key_namespace`.
pub fn profile_from_session_key_namespace(ns: &str) -> Option<String> {
    match ns {
        "main" => None,
        "main~" => Some("main".to_string()),
        other => Some(other.to_string()),
    }
}

/// Build a deterministic session key (`route_entries.py::build_session_key`).
///
/// Layout: `agent:<ns>:<platform>:<chat_type>[:<slack scope_id>][:<chat_id>][:<thread_id>][:<user>]`
pub fn build_session_key(
    source: &SessionSource,
    group_sessions_per_user: bool,
    thread_sessions_per_user: bool,
    profile: Option<&str>,
) -> String {
    if let Some(detached) = source.detached_route.as_deref() {
        return detached.to_string();
    }
    let is_dm = source.chat_type == "dm";
    let chat_id = source.chat_id.as_str();
    let thread_id = source.thread_id.as_deref().or(if is_dm {
        None
    } else {
        source.prospective_thread_id.as_deref()
    });
    let chat_type_slot = if thread_id.is_some() && source.thread_id.is_none() {
        "thread"
    } else {
        source.chat_type.as_str()
    };

    let isolate_user = if is_dm {
        chat_id.is_empty()
    } else {
        group_sessions_per_user
            && !(thread_id.is_some() && !thread_sessions_per_user)
            && !source.shared_session
    };

    let participant = if isolate_user || !is_dm {
        source.canonical_participant()
    } else {
        None
    };

    let mut parts: Vec<String> = vec![
        session_key_namespace(profile.or(source.profile.as_deref())),
        source.platform.as_str().to_string(),
        chat_type_slot.to_string(),
    ];

    if source.platform == Platform::Slack
        && let Some(scope) = source.effective_scope_id()
        && !scope.is_empty()
    {
        parts.push(scope.to_string());
    }
    if !chat_id.is_empty() {
        parts.push(chat_id.to_string());
    }

    let user_part = if isolate_user {
        participant.map(str::to_string)
    } else {
        None
    };
    let thread_part = thread_id.map(str::to_string);

    if is_dm {
        if let Some(u) = user_part {
            parts.push(u);
        }
        if let Some(t) = thread_part {
            parts.push(t);
        }
    } else {
        if let Some(t) = thread_part {
            parts.push(t);
        }
        if let Some(u) = user_part {
            parts.push(u);
        }
    }

    parts.join(":")
}

/// Parsed structure of a gateway session key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSessionKey {
    pub namespace: String,
    pub profile: Option<String>,
    pub platform: Platform,
    pub chat_type: String,
    pub scope_id: Option<String>,
    pub tail_segments: Vec<String>,
}

/// Parse a gateway session key of the form `agent:<ns>:<platform>:<chat_type>[:...]`.
pub fn parse_session_key(key: &str) -> Option<ParsedSessionKey> {
    let mut iter = key.split(':');
    let prefix = iter.next()?;
    if prefix != "agent" {
        return None;
    }
    let ns = iter.next()?.to_string();
    let platform = Platform::parse_str(iter.next()?)?;
    let chat_type = iter.next()?.to_string();
    let mut rest: Vec<String> = iter.map(str::to_string).collect();
    let scope_id = if platform == Platform::Slack && !rest.is_empty() {
        Some(rest.remove(0))
    } else {
        None
    };
    Some(ParsedSessionKey {
        profile: profile_from_session_key_namespace(&ns),
        namespace: ns,
        platform,
        chat_type,
        scope_id,
        tail_segments: rest,
    })
}

/// Authorization policy combining static allowlists (`*` wildcard supported) with `PairingStore`.
#[derive(Debug, Clone, Default)]
pub struct AllowlistPolicy {
    pub allow_all_users: bool,
    pub allowed_users: HashSet<String>,
    pub allowed_chats: HashSet<String>,
}

impl AllowlistPolicy {
    pub fn from_csv(users_csv: &str, chats_csv: &str) -> Self {
        let mut policy = Self::default();
        for u in users_csv
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if u == "*" {
                policy.allow_all_users = true;
            } else {
                policy.allowed_users.insert(u.to_string());
            }
        }
        for c in chats_csv
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            policy.allowed_chats.insert(c.to_string());
        }
        policy
    }

    pub fn is_authorized(
        &self,
        platform: Platform,
        user_id: Option<&str>,
        chat_id: Option<&str>,
        pairing: Option<&PairingStore>,
    ) -> bool {
        if self.allow_all_users {
            return true;
        }
        if let Some(cid) = chat_id
            && self.allowed_chats.contains(cid)
        {
            return true;
        }
        if let Some(uid) = user_id {
            if self.allowed_users.contains(uid) {
                return true;
            }
            if let Some(store) = pairing
                && store.is_approved(platform.as_str(), uid)
            {
                return true;
            }
        }
        false
    }
}

/// Persisted routing index entry (`route_entries.py::SessionEntry`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionEntry {
    pub session_key: String,
    pub session_id: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub platform: Option<Platform>,
    #[serde(default = "default_chat_type")]
    pub chat_type: String,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub suspended: bool,
    #[serde(default)]
    pub resume_pending: bool,
    #[serde(default)]
    pub active_turn_token: Option<String>,
    #[serde(default)]
    pub transport_profile: Option<String>,
    #[serde(default)]
    pub yolo_toggle: Option<bool>,
    #[serde(default)]
    pub origin: Option<SessionSource>,
}

/// Persistent routing index mapping `session_key -> SessionEntry`.
#[derive(Debug, Clone)]
pub struct SessionRoutingIndex {
    path: PathBuf,
    entries: BTreeMap<String, SessionEntry>,
}

impl SessionRoutingIndex {
    pub fn load(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref().to_path_buf();
        let entries = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<BTreeMap<String, SessionEntry>>(&s).ok())
            .unwrap_or_default();
        Self { path, entries }
    }

    pub fn get(&self, key: &str) -> Option<&SessionEntry> {
        self.entries.get(key)
    }

    pub fn upsert(&mut self, entry: SessionEntry) -> Result<(), String> {
        if is_path_unsafe(&entry.session_id, true) {
            return Err("Invalid session_id: potential directory traversal detected".to_string());
        }
        if is_path_unsafe(&entry.session_key, false) {
            return Err("Invalid session_key: potential directory traversal detected".to_string());
        }
        self.entries.insert(entry.session_key.clone(), entry);
        self.save()
    }

    pub fn save(&self) -> Result<(), String> {
        let json = serde_json::to_string_pretty(&self.entries).map_err(|e| e.to_string())?;
        atomic_write_text(&self.path, &json, ".sessions.").map_err(|e| e.to_string())
    }
}
