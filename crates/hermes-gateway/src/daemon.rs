//! `GatewayRunner` daemon lifecycle, profile multiplexing, token locks, and
//! two-stage message guard orchestration mirrored from
//! `./reference/hermes-agent/gateway/run.py` and `status.py`.

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::adapter::{PlatformAdapter, TwoStageMessageGuard};
use crate::ipc::{ControlIpcServer, default_control_handler};
use crate::session::Platform;

/// Exclusive token lock preventing two gateway processes from polling the same bot token.
pub struct TokenLock {
    pub path: PathBuf,
    _file: File,
}

impl TokenLock {
    /// Acquire a non-blocking exclusive OS lock on a hashed token file inside `locks_dir`.
    pub fn acquire(locks_dir: &Path, platform: Platform, token: &str) -> Result<Self, String> {
        std::fs::create_dir_all(locks_dir)
            .map_err(|e| format!("failed to create token lock dir: {e}"))?;
        let digest = hex::encode(Sha256::digest(token.as_bytes()));
        let path = locks_dir.join(format!("{}-{}.lock", platform.as_str(), &digest[..16]));
        let file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| format!("failed to open token lock '{}': {e}", path.display()))?;
        file.try_lock().map_err(|e| {
            format!(
                "bot token for {} is already locked by another gateway instance: {e}",
                platform.as_str()
            )
        })?;
        Ok(Self { path, _file: file })
    }
}

/// Multi-profile gateway daemon runner.
pub struct GatewayRunner {
    pub home: PathBuf,
    pub primary_profile: String,
    pub served_profiles: HashSet<String>,
    pub guard: Arc<TwoStageMessageGuard>,
    pub cancel: CancellationToken,
    adapters: Mutex<BTreeMap<(String, Platform), Arc<dyn PlatformAdapter>>>,
    token_locks: Mutex<Vec<TokenLock>>,
    ipc: Mutex<Option<ControlIpcServer>>,
}

impl GatewayRunner {
    pub fn new(home: impl AsRef<Path>, primary_profile: impl Into<String>) -> Self {
        let primary = primary_profile.into();
        let mut served = HashSet::new();
        served.insert("default".to_string());
        served.insert(primary.clone());
        Self {
            home: home.as_ref().to_path_buf(),
            primary_profile: primary,
            served_profiles: served,
            guard: Arc::new(TwoStageMessageGuard::new(2000, Duration::from_secs(300))),
            cancel: CancellationToken::new(),
            adapters: Mutex::new(BTreeMap::new()),
            token_locks: Mutex::new(Vec::new()),
            ipc: Mutex::new(None),
        }
    }

    pub fn add_multiplex_profile(&mut self, profile: impl Into<String>) {
        self.served_profiles.insert(profile.into());
    }

    pub fn serves_profile(&self, profile: &str) -> bool {
        self.served_profiles.contains(profile)
    }

    pub fn register_adapter(&self, profile: &str, adapter: Arc<dyn PlatformAdapter>) {
        self.adapters
            .lock()
            .insert((profile.to_string(), adapter.platform()), adapter);
    }

    pub fn get_adapter(
        &self,
        profile: &str,
        platform: Platform,
    ) -> Option<Arc<dyn PlatformAdapter>> {
        self.adapters
            .lock()
            .get(&(profile.to_string(), platform))
            .cloned()
    }

    pub fn acquire_token_lock(&self, platform: Platform, token: &str) -> Result<(), String> {
        let lock = TokenLock::acquire(&self.home.join("locks"), platform, token)?;
        self.token_locks.lock().push(lock);
        Ok(())
    }

    /// Start the local control IPC server and connect all registered adapters.
    pub async fn start(&self) -> Result<String, String> {
        let profiles: Vec<String> = self.served_profiles.iter().cloned().collect();
        let handler = default_control_handler(self.primary_profile.clone(), profiles);
        let server = ControlIpcServer::start(&self.home, handler).await?;
        let endpoint = server.endpoint.clone();
        *self.ipc.lock() = Some(server);

        let adapters: Vec<Arc<dyn PlatformAdapter>> =
            self.adapters.lock().values().cloned().collect();
        for adapter in adapters {
            adapter.connect().await?;
        }
        Ok(endpoint)
    }

    /// Gracefully disconnect adapters and shut down IPC.
    pub async fn shutdown(&self) {
        self.cancel.cancel();
        let adapters: Vec<Arc<dyn PlatformAdapter>> =
            self.adapters.lock().values().cloned().collect();
        for adapter in adapters {
            let _ = adapter.disconnect().await;
        }
        if let Some(ipc) = self.ipc.lock().take() {
            ipc.shutdown();
        }
    }
}
