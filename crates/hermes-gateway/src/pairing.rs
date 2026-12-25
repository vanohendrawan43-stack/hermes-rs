//! DM pairing store mirrored 1:1 from `./reference/hermes-agent/gateway/pairing.py`.
//!
//! Security properties:
//! - 8-char codes from 32-char unambiguous alphabet (`ABCDEFGHJKLMNPQRSTUVWXYZ23456789`)
//! - 1-hour expiry (`CODE_TTL_SECONDS = 3600`)
//! - 1 request per user per 10 min (`RATE_LIMIT_SECONDS = 600`)
//! - Max 3 pending codes per platform (`MAX_PENDING_PER_PLATFORM = 3`)
//! - Lockout for 1 hour after 5 failed approvals (`MAX_FAILED_ATTEMPTS = 5`, `LOCKOUT_SECONDS = 3600`)
//! - Atomic persistence (`0o600` on Unix via `atomic_write_text`)

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use hermes_memory::fs_utils::atomic_write_text;
use parking_lot::Mutex;
use rand::Rng;
use serde::{Deserialize, Serialize};

pub const ALPHABET: &str = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
pub const CODE_LENGTH: usize = 8;
pub const CODE_TTL_SECONDS: u64 = 3600;
pub const RATE_LIMIT_SECONDS: u64 = 600;
pub const LOCKOUT_SECONDS: u64 = 3600;
pub const MAX_PENDING_PER_PLATFORM: usize = 3;
pub const MAX_FAILED_ATTEMPTS: u32 = 5;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingPairing {
    pub code: String,
    pub user_id: String,
    pub created_at: u64,
    pub expires_at: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PlatformPairingData {
    pending: BTreeMap<String, PendingPairing>,
    approved: BTreeMap<String, u64>,
    last_request_by_user: BTreeMap<String, u64>,
    failed_attempts: u32,
    lockout_until: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestCodeOutcome {
    Issued(String),
    AlreadyApproved,
    RateLimited { retry_after_secs: u64 },
    PendingCapacityReached,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApproveOutcome {
    Approved { user_id: String },
    InvalidCode,
    Expired,
    LockedOut { retry_after_secs: u64 },
}

/// Thread-safe, disk-persisted DM pairing store.
pub struct PairingStore {
    dir: PathBuf,
    lock: Mutex<()>,
}

impl PairingStore {
    pub fn new(dir: impl AsRef<Path>) -> Self {
        Self {
            dir: dir.as_ref().to_path_buf(),
            lock: Mutex::new(()),
        }
    }

    fn platform_path(&self, platform: &str) -> PathBuf {
        let clean: String = platform
            .trim()
            .to_ascii_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        self.dir.join(format!("{clean}.json"))
    }

    fn load_platform(&self, platform: &str) -> PlatformPairingData {
        let p = self.platform_path(platform);
        std::fs::read_to_string(&p)
            .ok()
            .and_then(|s| serde_json::from_str::<PlatformPairingData>(&s).ok())
            .unwrap_or_default()
    }

    fn save_platform(&self, platform: &str, data: &PlatformPairingData) -> Result<(), String> {
        let p = self.platform_path(platform);
        let json = serde_json::to_string_pretty(data).map_err(|e| e.to_string())?;
        atomic_write_text(&p, &json, ".pairing.").map_err(|e| e.to_string())
    }

    fn prune_expired(data: &mut PlatformPairingData, now: u64) {
        data.pending.retain(|_, entry| entry.expires_at > now);
    }

    /// Generate a cryptographically random 8-char code from `ALPHABET`.
    pub fn generate_code() -> String {
        let bytes = ALPHABET.as_bytes();
        let mut rng = rand::rng();
        (0..CODE_LENGTH)
            .map(|_| {
                let idx = rng.random_range(0..bytes.len());
                bytes[idx] as char
            })
            .collect()
    }

    /// Issue a pairing code for `(platform, user_id)` at timestamp `now` (epoch seconds).
    pub fn request_code(
        &self,
        platform: &str,
        user_id: &str,
        now: u64,
    ) -> Result<RequestCodeOutcome, String> {
        let _guard = self.lock.lock();
        let mut data = self.load_platform(platform);
        Self::prune_expired(&mut data, now);

        if data.approved.contains_key(user_id) {
            return Ok(RequestCodeOutcome::AlreadyApproved);
        }

        if let Some(&last_ts) = data.last_request_by_user.get(user_id)
            && now < last_ts.saturating_add(RATE_LIMIT_SECONDS)
        {
            return Ok(RequestCodeOutcome::RateLimited {
                retry_after_secs: last_ts.saturating_add(RATE_LIMIT_SECONDS) - now,
            });
        }

        if data.pending.len() >= MAX_PENDING_PER_PLATFORM {
            return Ok(RequestCodeOutcome::PendingCapacityReached);
        }

        let code = Self::generate_code();
        data.pending.insert(
            code.clone(),
            PendingPairing {
                code: code.clone(),
                user_id: user_id.to_string(),
                created_at: now,
                expires_at: now.saturating_add(CODE_TTL_SECONDS),
            },
        );
        data.last_request_by_user.insert(user_id.to_string(), now);
        self.save_platform(platform, &data)?;
        Ok(RequestCodeOutcome::Issued(code))
    }

    /// Attempt to approve a pairing code at timestamp `now`.
    pub fn approve_code(
        &self,
        platform: &str,
        raw_code: &str,
        now: u64,
    ) -> Result<ApproveOutcome, String> {
        let _guard = self.lock.lock();
        let mut data = self.load_platform(platform);

        if data.lockout_until > now {
            return Ok(ApproveOutcome::LockedOut {
                retry_after_secs: data.lockout_until - now,
            });
        }
        if data.lockout_until > 0 && data.lockout_until <= now {
            data.lockout_until = 0;
            data.failed_attempts = 0;
        }

        let code = raw_code.trim().to_ascii_uppercase();
        if let Some(entry) = data.pending.remove(&code) {
            if entry.expires_at <= now {
                self.save_platform(platform, &data)?;
                return Ok(ApproveOutcome::Expired);
            }
            data.approved.insert(entry.user_id.clone(), now);
            data.failed_attempts = 0;
            self.save_platform(platform, &data)?;
            return Ok(ApproveOutcome::Approved {
                user_id: entry.user_id,
            });
        }

        data.failed_attempts = data.failed_attempts.saturating_add(1);
        if data.failed_attempts >= MAX_FAILED_ATTEMPTS {
            data.lockout_until = now.saturating_add(LOCKOUT_SECONDS);
            self.save_platform(platform, &data)?;
            return Ok(ApproveOutcome::LockedOut {
                retry_after_secs: LOCKOUT_SECONDS,
            });
        }
        self.save_platform(platform, &data)?;
        Ok(ApproveOutcome::InvalidCode)
    }

    pub fn is_approved(&self, platform: &str, user_id: &str) -> bool {
        let _guard = self.lock.lock();
        let data = self.load_platform(platform);
        data.approved.contains_key(user_id)
    }

    pub fn revoke(&self, platform: &str, user_id: &str) -> Result<bool, String> {
        let _guard = self.lock.lock();
        let mut data = self.load_platform(platform);
        let removed = data.approved.remove(user_id).is_some();
        if removed {
            self.save_platform(platform, &data)?;
        }
        Ok(removed)
    }

    pub fn list_pending(&self, platform: &str, now: u64) -> Vec<PendingPairing> {
        let _guard = self.lock.lock();
        let mut data = self.load_platform(platform);
        Self::prune_expired(&mut data, now);
        data.pending.into_values().collect()
    }
}
