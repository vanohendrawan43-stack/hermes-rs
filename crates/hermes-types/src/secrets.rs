//! Scope-bound secret storage contract and local profile backend,
//! mirrored 1:1 from `reference/hermes-agent/hermes_secret_port/`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use thiserror::Error;
use zeroize::Zeroizing;

use crate::config::load_dotenv_file;

/// Secret ownership levels matching `hermes_secret_port/base.py::LEVELS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecretLevel {
    Agent,
    Owner,
    Tenant,
}

impl SecretLevel {
    pub fn parse_str(s: &str) -> std::result::Result<Self, SecretError> {
        match s {
            "agent" => Ok(Self::Agent),
            "owner" => Ok(Self::Owner),
            "tenant" => Ok(Self::Tenant),
            _ => Err(SecretError::InvalidLevel),
        }
    }
}

/// Errors emitted by `SecretStore` implementations.
/// Never include secret plaintext values in any error variant.
#[derive(Debug, Error)]
pub enum SecretError {
    #[error("not a secret level; the secret levels are 'agent', 'owner' and 'tenant'")]
    InvalidLevel,

    #[error("secret store pin refused: {0}")]
    PinRefused(String),

    #[error("secret store admin refused: {0}")]
    AdminRefused(String),

    #[error("secret level refused: {0}")]
    LevelRefused(String),

    #[error("the credential write failed: {operation} '{key}'")]
    WriteFailed { operation: String, key: String },
}

/// Scope-bound secret store interface (`hermes_secret_port/base.py::SecretStore`).
pub trait SecretStore: Send + Sync {
    fn get(&self, name: &str) -> std::result::Result<Option<Zeroizing<String>>, SecretError>;
    fn names(&self) -> std::result::Result<Vec<String>, SecretError>;
    fn set(
        &self,
        name: &str,
        value: &str,
        level: SecretLevel,
    ) -> std::result::Result<(), SecretError>;
    fn delete(&self, name: &str, level: SecretLevel) -> std::result::Result<bool, SecretError>;
    fn get_auth(&self, provider: &str) -> std::result::Result<Option<Value>, SecretError>;
    fn set_auth(&self, provider: &str, record: Value) -> std::result::Result<(), SecretError>;
}

/// Profile-local secret store backed by `<home>/.env` and `<home>/auth.json`.
/// Mirrors `hermes_secret_port/local.py::LocalSecretStore`.
#[derive(Debug, Clone)]
pub struct LocalSecretStore {
    home: PathBuf,
}

impl LocalSecretStore {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self { home: home.into() }
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    fn env_path(&self) -> PathBuf {
        self.home.join(".env")
    }

    fn auth_path(&self) -> PathBuf {
        self.home.join("auth.json")
    }

    fn require_agent_level(level: SecretLevel) -> std::result::Result<(), SecretError> {
        if level != SecretLevel::Agent {
            return Err(SecretError::LevelRefused(
                "the local secret store holds the agent level only".to_string(),
            ));
        }
        Ok(())
    }

    fn read_env_map(&self) -> BTreeMap<String, String> {
        load_dotenv_file(&self.env_path()).unwrap_or_default()
    }

    fn write_env_map(
        &self,
        map: &BTreeMap<String, String>,
        operation: &str,
        key: &str,
    ) -> std::result::Result<(), SecretError> {
        let mut out = String::new();
        for (k, v) in map {
            let escaped = v.replace('\\', "\\\\").replace('"', "\\\"");
            out.push_str(&format!("{k}=\"{escaped}\"\n"));
        }
        atomic_write_secret(&self.env_path(), out.as_bytes(), operation, key)
    }

    fn read_auth_store(&self) -> Map<String, Value> {
        let path = self.auth_path();
        if !path.exists() {
            return Map::new();
        }
        fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    }
}

impl SecretStore for LocalSecretStore {
    fn get(&self, name: &str) -> std::result::Result<Option<Zeroizing<String>>, SecretError> {
        Ok(self.read_env_map().remove(name).map(Zeroizing::new))
    }

    fn names(&self) -> std::result::Result<Vec<String>, SecretError> {
        Ok(self.read_env_map().into_keys().collect())
    }

    fn set(
        &self,
        name: &str,
        value: &str,
        level: SecretLevel,
    ) -> std::result::Result<(), SecretError> {
        Self::require_agent_level(level)?;
        let mut map = self.read_env_map();
        map.insert(name.to_owned(), value.to_owned());
        self.write_env_map(&map, "set", name)
    }

    fn delete(&self, name: &str, level: SecretLevel) -> std::result::Result<bool, SecretError> {
        Self::require_agent_level(level)?;
        let mut map = self.read_env_map();
        let existed = map.remove(name).is_some();
        if existed {
            self.write_env_map(&map, "delete", name)?;
        }
        Ok(existed)
    }

    fn get_auth(&self, provider: &str) -> std::result::Result<Option<Value>, SecretError> {
        let store = self.read_auth_store();
        Ok(store
            .get("providers")
            .and_then(Value::as_object)
            .and_then(|p| p.get(provider))
            .cloned())
    }

    fn set_auth(&self, provider: &str, record: Value) -> std::result::Result<(), SecretError> {
        let mut store = self.read_auth_store();
        let providers = store
            .entry("providers")
            .or_insert_with(|| Value::Object(Map::new()));
        if !providers.is_object() {
            *providers = Value::Object(Map::new());
        }
        if let Some(obj) = providers.as_object_mut() {
            obj.insert(provider.to_owned(), record);
        }
        let bytes = serde_json::to_vec_pretty(&Value::Object(store)).map_err(|_| {
            SecretError::WriteFailed {
                operation: "set_auth".to_string(),
                key: provider.to_owned(),
            }
        })?;
        atomic_write_secret(&self.auth_path(), &bytes, "set_auth", provider)
    }
}

fn atomic_write_secret(
    path: &Path,
    bytes: &[u8],
    operation: &str,
    key: &str,
) -> std::result::Result<(), SecretError> {
    let fail = || SecretError::WriteFailed {
        operation: operation.to_owned(),
        key: key.to_owned(),
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|_| fail())?;
    }
    let tmp = path.with_extension("secret.tmp");
    fs::write(&tmp, bytes).map_err(|_| fail())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, path).map_err(|_| fail())?;
    Ok(())
}
