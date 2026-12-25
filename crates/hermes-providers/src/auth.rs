//! Multi-key `CredentialPool`, Anthropic OAuth token detection, and `key_cmd`
//! token minting mirrored from `agent/credential_pool/` & `hermes_cli/auth.py`.

use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Deserialize;
use tokio::process::Command;
use zeroize::Zeroizing;

use crate::{ProviderError, ProviderResult};

/// Returns `true` when `token` is an Anthropic OAuth token (`sk-ant-oat01...`).
pub fn is_anthropic_oauth_token(token: &str) -> bool {
    token.trim().starts_with("sk-ant-oat01")
}

#[derive(Debug)]
struct KeySlot {
    secret: Zeroizing<String>,
    cooldown_until: Option<Instant>,
    error_count: u32,
}

/// Thread-safe multi-key rotation pool with per-key cooldowns on 429/401.
#[derive(Debug)]
pub struct CredentialPool {
    slots: Mutex<Vec<KeySlot>>,
    cursor: Mutex<usize>,
}

impl CredentialPool {
    pub fn new(keys: Vec<String>) -> Self {
        let slots = keys
            .into_iter()
            .map(|k| k.trim().to_owned())
            .filter(|k| !k.is_empty())
            .map(|k| KeySlot {
                secret: Zeroizing::new(k),
                cooldown_until: None,
                error_count: 0,
            })
            .collect();
        Self {
            slots: Mutex::new(slots),
            cursor: Mutex::new(0),
        }
    }

    pub fn from_single(key: impl Into<String>) -> Self {
        Self::new(vec![key.into()])
    }

    pub fn is_empty(&self) -> bool {
        self.slots.lock().is_empty()
    }

    pub fn len(&self) -> usize {
        self.slots.lock().len()
    }

    /// Acquire the next healthy key (skipping keys currently in cooldown).
    /// If all keys are in cooldown, returns the key whose cooldown expires earliest.
    pub fn acquire(&self) -> ProviderResult<Zeroizing<String>> {
        let slots = self.slots.lock();
        if slots.is_empty() {
            return Err(ProviderError::Auth(
                "no API credentials configured".to_string(),
            ));
        }
        let now = Instant::now();
        let mut cursor = self.cursor.lock();
        let n = slots.len();
        for offset in 0..n {
            let idx = (*cursor + offset) % n;
            let ready = slots[idx].cooldown_until.is_none_or(|until| now >= until);
            if ready {
                *cursor = idx;
                return Ok(slots[idx].secret.clone());
            }
        }
        // All keys are cooling down: pick the soonest-expiring slot.
        let (best_idx, _) = slots
            .iter()
            .enumerate()
            .min_by_key(|(_, s)| s.cooldown_until.unwrap_or(now))
            .ok_or_else(|| ProviderError::Auth("no API credentials configured".to_string()))?;
        *cursor = best_idx;
        Ok(slots[best_idx].secret.clone())
    }

    /// Mark the given key as rate-limited/failed and rotate the cursor to the next slot.
    pub fn mark_failed(&self, failed_key: &str, cooldown: Duration) {
        let mut slots = self.slots.lock();
        let now = Instant::now();
        if let Some((idx, slot)) = slots
            .iter_mut()
            .enumerate()
            .find(|(_, s)| s.secret.as_str() == failed_key)
        {
            slot.error_count = slot.error_count.saturating_add(1);
            slot.cooldown_until = Some(now + cooldown);
            let mut cursor = self.cursor.lock();
            if *cursor == idx && !slots.is_empty() {
                *cursor = (idx + 1) % slots.len();
            }
        }
    }

    /// Clear cooldown state for a key after a successful API call.
    pub fn mark_success(&self, key: &str) {
        let mut slots = self.slots.lock();
        if let Some(slot) = slots.iter_mut().find(|s| s.secret.as_str() == key) {
            slot.cooldown_until = None;
            slot.error_count = 0;
        }
    }
}

#[derive(Debug, Deserialize)]
struct KeyCmdJson {
    access_token: String,
    #[serde(default)]
    expires_in: Option<u64>,
}

/// Mint a bearer token via `providers.<name>.key_cmd`.
/// Accepts either a bare token on stdout or JSON `{"access_token": "...", "expires_in": N}`.
pub async fn run_key_cmd(cmd: &str) -> ProviderResult<(Zeroizing<String>, Option<Duration>)> {
    let output = if cfg!(windows) {
        Command::new("cmd").args(["/C", cmd]).output().await?
    } else {
        Command::new("sh").args(["-c", cmd]).output().await?
    };

    if !output.status.success() {
        return Err(ProviderError::Auth(format!(
            "key_cmd exited with status {}",
            output.status
        )));
    }

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if stdout.is_empty() {
        return Err(ProviderError::Auth(
            "key_cmd produced empty output".to_string(),
        ));
    }

    if stdout.starts_with('{')
        && let Ok(parsed) = serde_json::from_str::<KeyCmdJson>(&stdout)
    {
        return Ok((
            Zeroizing::new(parsed.access_token),
            parsed.expires_in.map(Duration::from_secs),
        ));
    }

    Ok((Zeroizing::new(stdout), None))
}
