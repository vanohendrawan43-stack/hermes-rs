//! Bot Mode roster, DM chain anti-loop / hop-limit guard, and cross-connection
//! `bot_relay/` file mailbox mirrored 1:1 from `./reference/hermes-agent/bots/`
//! (`dm_chain.py`, `dm_delivery.py`, `relay.py`, `roster_probe.py`) and `agent/bot_chain.py`.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use hermes_memory::fs_utils::atomic_write_text;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const DEFAULT_MAX_HOPS: u32 = 4;
pub const ROSTER_FRESH_SECONDS: u64 = 600;
pub const DEFAULT_ENVELOPE_TTL_SECONDS: u64 = 900;
pub const NO_REPLY_MARKER: &str = "[no reply needed]";

// =============================================================================
// 1. Bot Roster
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotProfile {
    pub profile: String,
    pub handle: String,
    pub display_name: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub persona: Option<String>,
    #[serde(default)]
    pub toolsets: Vec<String>,
    #[serde(default)]
    pub connection_id: Option<String>,
    #[serde(default = "default_true")]
    pub online: bool,
}

fn default_true() -> bool {
    true
}

impl BotProfile {
    /// Canonical author identity (`bot:<profile>` or `bot:<connection>/<profile>`).
    pub fn author_id(&self) -> String {
        if let Some(conn) = self.connection_id.as_deref().filter(|s| !s.is_empty()) {
            format!("bot:{conn}/{}", self.profile)
        } else {
            format!("bot:{}", self.profile)
        }
    }
}

/// In-memory & serializable Bot Mode roster supporting `@handle`, `profile`, and `profile@conn` lookup.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BotRoster {
    pub updated_at: u64,
    pub bots: Vec<BotProfile>,
}

impl BotRoster {
    pub fn upsert(&mut self, bot: BotProfile, now: u64) {
        self.updated_at = now;
        if let Some(existing) = self
            .bots
            .iter_mut()
            .find(|b| b.profile == bot.profile && b.connection_id == bot.connection_id)
        {
            *existing = bot;
        } else {
            self.bots.push(bot);
        }
    }

    pub fn resolve(&self, raw_target: &str) -> Option<&BotProfile> {
        let target = raw_target.trim().trim_start_matches('@');
        if let Some((prof, conn)) = target.split_once('@') {
            return self.bots.iter().find(|b| {
                b.profile.eq_ignore_ascii_case(prof)
                    && b.connection_id
                        .as_deref()
                        .is_some_and(|c| c.eq_ignore_ascii_case(conn))
            });
        }
        self.bots.iter().find(|b| {
            b.profile.eq_ignore_ascii_case(target)
                || b.handle.eq_ignore_ascii_case(target)
                || b.display_name.eq_ignore_ascii_case(target)
        })
    }

    pub fn is_fresh(&self, now: u64) -> bool {
        self.updated_at > 0 && now.saturating_sub(self.updated_at) <= ROSTER_FRESH_SECONDS
    }
}

// =============================================================================
// 2. DM Chain Anti-Loop / Hop-Limit Guard (`agent/bot_chain.py` + `bots/dm_chain.py`)
// =============================================================================

#[derive(Debug, Clone, Default)]
struct ChainState {
    hops: u32,
    turn_author_bot_id: Option<String>,
    no_reply_from: Option<String>,
    asks: HashSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainAdmission {
    pub admitted: Vec<String>,
    pub notify_only: Vec<String>,
    pub refused: BTreeMap<String, String>,
    pub next_hops: u32,
}

pub struct BotChainGuard {
    enabled: bool,
    max_hops: u32,
    bot_replies_expect_reply: bool,
    chains: Mutex<BTreeMap<String, ChainState>>,
}

impl BotChainGuard {
    pub fn new(enabled: bool, max_hops: u32, bot_replies_expect_reply: bool) -> Self {
        Self {
            enabled,
            max_hops,
            bot_replies_expect_reply,
            chains: Mutex::new(BTreeMap::new()),
        }
    }

    /// Record turn start for `session_id`: a human turn (`bot_author_id == None`) resets the chain;
    /// a bot-authored turn advances the hop count and tracks `no_reply_from`.
    pub fn on_turn_start(
        &self,
        session_id: &str,
        bot_author_id: Option<&str>,
        envelope_hops: u32,
        is_no_reply: bool,
    ) {
        if !self.enabled {
            return;
        }
        let mut map = self.chains.lock();
        match bot_author_id {
            None => {
                map.insert(session_id.to_string(), ChainState::default());
            }
            Some(author) => {
                let st = map.entry(session_id.to_string()).or_default();
                st.hops = st.hops.saturating_add(1).max(envelope_hops);
                st.turn_author_bot_id = Some(author.to_string());
                st.no_reply_from = if is_no_reply {
                    Some(author.to_string())
                } else {
                    None
                };
            }
        }
    }

    /// Carry chain state across session rotation (e.g. compression).
    pub fn carry_chain(&self, old_session_id: &str, new_session_id: &str) {
        let mut map = self.chains.lock();
        if let Some(st) = map.remove(old_session_id) {
            map.entry(new_session_id.to_string()).or_insert(st);
        }
    }

    fn ask_digest(recipient: &str, body: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(recipient.as_bytes());
        hasher.update(b"\0");
        hasher.update(body.trim().as_bytes());
        hex::encode(hasher.finalize())
    }

    /// Admit or refuse a `message_agent` call to `recipients` with `body`.
    pub fn admit_send(
        &self,
        session_id: &str,
        recipients: &[String],
        body: &str,
    ) -> ChainAdmission {
        if !self.enabled {
            return ChainAdmission {
                admitted: recipients.to_vec(),
                notify_only: Vec::new(),
                refused: BTreeMap::new(),
                next_hops: 1,
            };
        }

        let mut map = self.chains.lock();
        let st = map.entry(session_id.to_string()).or_default();
        let next_hops = st.hops.saturating_add(1);

        let mut admitted = Vec::new();
        let mut notify_only = Vec::new();
        let mut refused = BTreeMap::new();

        if next_hops > self.max_hops {
            for r in recipients {
                refused.insert(
                    r.clone(),
                    format!(
                        "bot loop guard: hop limit {} exceeded (hop {next_hops})",
                        self.max_hops
                    ),
                );
            }
            return ChainAdmission {
                admitted,
                notify_only,
                refused,
                next_hops,
            };
        }

        for r in recipients {
            if st.no_reply_from.as_deref() == Some(r.as_str()) {
                refused.insert(
                    r.clone(),
                    format!("cannot reply back to notify-only sender '{r}'"),
                );
                continue;
            }
            let digest = Self::ask_digest(r, body);
            if st.asks.contains(&digest) {
                refused.insert(
                    r.clone(),
                    format!("duplicate message to '{r}' in the same bot chain"),
                );
                continue;
            }
            st.asks.insert(digest);

            if !self.bot_replies_expect_reply
                && st.turn_author_bot_id.as_deref() == Some(r.as_str())
            {
                notify_only.push(r.clone());
            } else {
                admitted.push(r.clone());
            }
        }

        if !admitted.is_empty() || !notify_only.is_empty() {
            st.hops = next_hops;
        }

        ChainAdmission {
            admitted,
            notify_only,
            refused,
            next_hops,
        }
    }
}

// =============================================================================
// 3. Cross-Connection Relay Mailbox (`bot_relay/`)
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayEnvelope {
    pub envelope_id: String,
    pub from_author: String,
    pub to_profile: String,
    pub to_connection_id: Option<String>,
    pub body: String,
    pub wake: String, // "notify" | "none"
    pub hops: u32,
    pub created_at: u64,
    pub ttl_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayReply {
    pub envelope_id: String,
    pub status: String, // "delivered" | "queued_expired" | "delivery_timeout" | "failed"
    pub reply_body: Option<String>,
    pub error: Option<String>,
    pub replied_at: u64,
}

/// Plain-file cross-connection mailbox under `<root>/bot_relay/` (`roster.json`, `outbox/`, `claimed/`, `replies/`).
pub struct BotRelayMailbox {
    root: PathBuf,
    lock: Mutex<()>,
}

impl BotRelayMailbox {
    pub fn new(hermes_root: impl AsRef<Path>) -> Self {
        Self {
            root: hermes_root.as_ref().join("bot_relay"),
            lock: Mutex::new(()),
        }
    }

    fn roster_path(&self) -> PathBuf {
        self.root.join("roster.json")
    }

    fn outbox_dir(&self) -> PathBuf {
        self.root.join("outbox")
    }

    fn claimed_dir(&self) -> PathBuf {
        self.root.join("claimed")
    }

    fn replies_dir(&self) -> PathBuf {
        self.root.join("replies")
    }

    pub fn sync_roster(&self, roster: &BotRoster) -> Result<(), String> {
        let _g = self.lock.lock();
        let json = serde_json::to_string_pretty(roster).map_err(|e| e.to_string())?;
        atomic_write_text(&self.roster_path(), &json, ".roster.").map_err(|e| e.to_string())
    }

    pub fn read_roster(&self) -> BotRoster {
        let _g = self.lock.lock();
        std::fs::read_to_string(self.roster_path())
            .ok()
            .and_then(|s| serde_json::from_str::<BotRoster>(&s).ok())
            .unwrap_or_default()
    }

    /// Enqueue an outbound DM envelope; fails fast with `"runtime_offline"` when the roster is stale
    /// or the target bot is offline/missing.
    pub fn enqueue_envelope(
        &self,
        from_author: &str,
        target: &str,
        body: &str,
        wake: &str,
        hops: u32,
        now: u64,
    ) -> Result<RelayEnvelope, String> {
        let _g = self.lock.lock();
        let roster = std::fs::read_to_string(self.roster_path())
            .ok()
            .and_then(|s| serde_json::from_str::<BotRoster>(&s).ok())
            .unwrap_or_default();

        if !roster.is_fresh(now) {
            return Err("runtime_offline: relay roster is stale or missing".to_string());
        }
        let bot = roster
            .resolve(target)
            .ok_or_else(|| format!("runtime_offline: unknown remote bot '{target}'"))?;
        if !bot.online {
            return Err(format!("runtime_offline: bot '{}' is offline", bot.profile));
        }

        let env = RelayEnvelope {
            envelope_id: format!("env_{}", Uuid::new_v4().simple()),
            from_author: from_author.to_string(),
            to_profile: bot.profile.clone(),
            to_connection_id: bot.connection_id.clone(),
            body: body.to_string(),
            wake: wake.to_string(),
            hops,
            created_at: now,
            ttl_seconds: DEFAULT_ENVELOPE_TTL_SECONDS,
        };
        let path = self.outbox_dir().join(format!("{}.json", env.envelope_id));
        let json = serde_json::to_string_pretty(&env).map_err(|e| e.to_string())?;
        atomic_write_text(&path, &json, ".env.").map_err(|e| e.to_string())?;
        Ok(env)
    }

    /// Drain queued envelopes from `outbox/` into `claimed/`, rejecting expired ones into `replies/`.
    pub fn drain_outbox(&self, now: u64) -> Result<Vec<RelayEnvelope>, String> {
        let _g = self.lock.lock();
        let outbox = self.outbox_dir();
        if !outbox.exists() {
            return Ok(Vec::new());
        }
        std::fs::create_dir_all(self.claimed_dir()).map_err(|e| e.to_string())?;
        let mut drained = Vec::new();
        let entries = std::fs::read_dir(&outbox).map_err(|e| e.to_string())?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(env) = serde_json::from_str::<RelayEnvelope>(&raw) else {
                continue;
            };
            let _ = std::fs::remove_file(&path);
            if now > env.created_at.saturating_add(env.ttl_seconds) {
                let expired_reply = RelayReply {
                    envelope_id: env.envelope_id.clone(),
                    status: "queued_expired".to_string(),
                    reply_body: None,
                    error: Some("envelope TTL expired before drain".to_string()),
                    replied_at: now,
                };
                let rpath = self.replies_dir().join(format!("{}.json", env.envelope_id));
                if let Ok(rjson) = serde_json::to_string_pretty(&expired_reply) {
                    let _ = atomic_write_text(&rpath, &rjson, ".reply.");
                }
                continue;
            }
            let cpath = self.claimed_dir().join(format!("{}.json", env.envelope_id));
            let _ = atomic_write_text(&cpath, &raw, ".claimed.");
            drained.push(env);
        }
        Ok(drained)
    }

    /// Post a reply for a claimed envelope and remove its claimed file.
    pub fn post_reply(&self, reply: &RelayReply) -> Result<(), String> {
        let _g = self.lock.lock();
        let rpath = self
            .replies_dir()
            .join(format!("{}.json", reply.envelope_id));
        let json = serde_json::to_string_pretty(reply).map_err(|e| e.to_string())?;
        atomic_write_text(&rpath, &json, ".reply.").map_err(|e| e.to_string())?;
        let cpath = self
            .claimed_dir()
            .join(format!("{}.json", reply.envelope_id));
        let _ = std::fs::remove_file(cpath);
        Ok(())
    }

    pub fn read_reply(&self, envelope_id: &str) -> Option<RelayReply> {
        let _g = self.lock.lock();
        let rpath = self.replies_dir().join(format!("{envelope_id}.json"));
        std::fs::read_to_string(rpath)
            .ok()
            .and_then(|s| serde_json::from_str::<RelayReply>(&s).ok())
    }
}
