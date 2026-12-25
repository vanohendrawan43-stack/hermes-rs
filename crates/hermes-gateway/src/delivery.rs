//! Delivery routing, silence-narration filter, dead-target tracking, and persistent
//! delivery ledger mirrored from `./reference/hermes-agent/gateway/delivery.py`.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use hermes_memory::fs_utils::atomic_write_text;
use parking_lot::Mutex;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::session::Platform;

pub const MAX_PLATFORM_OUTPUT: usize = 4000;

static SILENCE_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(
        r"(?i)^[\s*_~`]*\(?\s*(silent|silence|no\s+response|no\s+reply)\s*\.?\)?[\s*_~`]*$|^[\s*_~`]*[\u{1F507}\.\u{2026}]+[\s*_~`]*$",
    )
    .expect("valid SILENCE_RE")
});

/// True when `content` is *only* a silence-narration token (`(silent)`, `🔇`, `.`, `…`).
pub fn is_silence_narration(content: &str) -> bool {
    let trimmed = content.trim();
    !trimmed.is_empty() && trimmed.len() <= 64 && SILENCE_RE.is_match(trimmed)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeliveryTarget {
    Explicit { platform: Platform, chat_id: String },
    HomeChannel { platform: Platform },
    Origin,
    Local { path: PathBuf },
}

impl DeliveryTarget {
    /// Parse `"telegram:123456"`, `"telegram"`, `"origin"`, or `"local"`.
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.eq_ignore_ascii_case("origin") {
            return Some(Self::Origin);
        }
        if s.eq_ignore_ascii_case("local") {
            return Some(Self::Local {
                path: PathBuf::from("cron_output.md"),
            });
        }
        if let Some((plat, chat)) = s.split_once(':')
            && let Some(platform) = Platform::parse_str(plat)
            && !chat.trim().is_empty()
        {
            return Some(Self::Explicit {
                platform,
                chat_id: chat.trim().to_string(),
            });
        }
        Platform::parse_str(s).map(|platform| Self::HomeChannel { platform })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliveryRecord {
    pub delivery_id: String,
    pub platform: Platform,
    pub chat_id: String,
    pub success: bool,
    #[serde(default)]
    pub message_id: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    pub timestamp: DateTime<Utc>,
}

/// Persistent delivery ledger with dead-target registry.
pub struct DeliveryLedger {
    path: PathBuf,
    records: Mutex<Vec<DeliveryRecord>>,
    dead_targets: Mutex<HashSet<String>>,
    home_channels: Mutex<BTreeMap<Platform, String>>,
}

impl DeliveryLedger {
    pub fn load(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref().to_path_buf();
        let records = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<DeliveryRecord>>(&s).ok())
            .unwrap_or_default();
        Self {
            path,
            records: Mutex::new(records),
            dead_targets: Mutex::new(HashSet::new()),
            home_channels: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn set_home_channel(&self, platform: Platform, chat_id: impl Into<String>) {
        self.home_channels.lock().insert(platform, chat_id.into());
    }

    pub fn home_channel(&self, platform: Platform) -> Option<String> {
        self.home_channels.lock().get(&platform).cloned()
    }

    pub fn mark_dead_target(&self, platform: Platform, chat_id: &str) {
        self.dead_targets
            .lock()
            .insert(format!("{}:{chat_id}", platform.as_str()));
    }

    pub fn is_dead_target(&self, platform: Platform, chat_id: &str) -> bool {
        self.dead_targets
            .lock()
            .contains(&format!("{}:{chat_id}", platform.as_str()))
    }

    pub fn record(&self, rec: DeliveryRecord) -> Result<(), String> {
        let mut guard = self.records.lock();
        guard.push(rec);
        let json = serde_json::to_string_pretty(&*guard).map_err(|e| e.to_string())?;
        atomic_write_text(&self.path, &json, ".deliveries.").map_err(|e| e.to_string())
    }

    pub fn list(&self) -> Vec<DeliveryRecord> {
        self.records.lock().clone()
    }
}
