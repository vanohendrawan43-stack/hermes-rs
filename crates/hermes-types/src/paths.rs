//! `HERMES_HOME` and named profile path resolution, mirrored 1:1 from
//! `reference/hermes-agent/hermes_constants.py`.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use crate::constants::is_valid_profile_id;
use crate::{HermesError, Result};

/// Resolved Hermes home directory and standard subdirectories/files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HermesPaths {
    home: PathBuf,
}

impl HermesPaths {
    /// Create a `HermesPaths` rooted at an explicit directory.
    pub fn from_home(home: impl Into<PathBuf>) -> Self {
        Self { home: home.into() }
    }

    /// Resolve `HERMES_HOME` using the process environment:
    /// 1. Explicit profile name (`-p/--profile`) under the Hermes root
    /// 2. `HERMES_HOME` environment variable
    /// 3. Platform default (`~/.hermes` on POSIX, `%LOCALAPPDATA%\hermes` on Windows)
    ///    with optional `HERMES_DATA_DIR_SUFFIX`
    pub fn resolve(profile: Option<&str>) -> Result<Self> {
        let env_map: HashMap<String, String> = std::env::vars().collect();
        Self::resolve_with_env(profile, &env_map)
    }

    /// Deterministic resolution against an explicit environment map (ideal for testing).
    pub fn resolve_with_env(profile: Option<&str>, env: &HashMap<String, String>) -> Result<Self> {
        let env_home = get_env_ci(env, "HERMES_HOME")
            .map(str::trim)
            .filter(|v| !v.is_empty());

        let base_home = if let Some(raw) = env_home {
            expand_home_str(raw, env)
        } else {
            platform_default_hermes_home(env)?
        };

        let home = if let Some(prof) = profile {
            let trimmed = prof.trim();
            if trimmed.is_empty() || trimmed == "default" {
                profile_layout_root(&base_home)
            } else {
                if !is_valid_profile_id(trimmed) {
                    return Err(HermesError::Path(format!(
                        "invalid profile name {trimmed:?}: must match ^[a-z0-9][a-z0-9_-]{{0,63}}$"
                    )));
                }
                let root = profile_layout_root(&base_home);
                let tombstone = root.join("profiles").join(".deleted").join(trimmed);
                if tombstone.exists() {
                    return Err(HermesError::Path(format!(
                        "profile {trimmed:?} was deleted and cannot be resurrected (tombstone at {})",
                        tombstone.display()
                    )));
                }
                root.join("profiles").join(trimmed)
            }
        } else {
            base_home
        };

        Ok(Self { home })
    }

    /// The active `HERMES_HOME` directory.
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// The root Hermes directory (stripping `profiles/<name>` if this is a named profile).
    pub fn root(&self) -> PathBuf {
        profile_layout_root(&self.home)
    }

    /// The named profile identifier if this home is under `<root>/profiles/<name>`.
    pub fn profile_name(&self) -> Option<String> {
        profile_layout_name(&self.home)
    }

    /// Check if this profile has been retired via a `.deleted/<name>` tombstone.
    pub fn is_retired_profile(&self) -> bool {
        if let Some(name) = self.profile_name() {
            self.root()
                .join("profiles")
                .join(".deleted")
                .join(name)
                .exists()
        } else {
            false
        }
    }

    /// Path to `config.yaml`.
    pub fn config_path(&self) -> PathBuf {
        self.home.join("config.yaml")
    }

    /// Path to `.env`.
    pub fn env_path(&self) -> PathBuf {
        self.home.join(".env")
    }

    /// Path to `auth.json`.
    pub fn auth_path(&self) -> PathBuf {
        self.home.join("auth.json")
    }

    /// Path to `state.db` (SQLite primary store).
    pub fn state_db_path(&self) -> PathBuf {
        self.home.join("state.db")
    }

    /// Path to `SOUL.md`.
    pub fn soul_md_path(&self) -> PathBuf {
        self.home.join("SOUL.md")
    }

    /// Directory containing `MEMORY.md` and `USER.md`.
    pub fn memories_dir(&self) -> PathBuf {
        self.home.join("memories")
    }

    pub fn memory_md_path(&self) -> PathBuf {
        self.memories_dir().join("MEMORY.md")
    }

    pub fn user_md_path(&self) -> PathBuf {
        self.memories_dir().join("USER.md")
    }

    /// Skills directory (`<home>/skills`).
    pub fn skills_dir(&self) -> PathBuf {
        self.home.join("skills")
    }

    /// Cron directory (`<home>/cron`).
    pub fn cron_dir(&self) -> PathBuf {
        self.home.join("cron")
    }

    /// Logs directory (`<home>/logs`).
    pub fn logs_dir(&self) -> PathBuf {
        self.home.join("logs")
    }

    /// Attachments staging directory (`<home>/attachments`).
    pub fn attachments_dir(&self) -> PathBuf {
        self.home.join("attachments")
    }

    /// Pairing directory (`<home>/platforms/pairing`).
    pub fn pairing_dir(&self) -> PathBuf {
        self.home.join("platforms").join("pairing")
    }

    /// Plugins directory (`<home>/plugins`).
    pub fn plugins_dir(&self) -> PathBuf {
        self.home.join("plugins")
    }

    /// Active profile sticky file at the Hermes root.
    pub fn active_profile_path(&self) -> PathBuf {
        self.root().join("active_profile")
    }
}

/// Platform default Hermes home (`~/.hermes` on POSIX, `%LOCALAPPDATA%\hermes` on Windows)
/// with `HERMES_DATA_DIR_SUFFIX` appended.
pub fn platform_default_hermes_home(env: &HashMap<String, String>) -> Result<PathBuf> {
    let suffix = get_env_ci(env, "HERMES_DATA_DIR_SUFFIX").unwrap_or("");
    if cfg!(windows) {
        let local_appdata = get_env_ci(env, "LOCALAPPDATA")
            .map(str::trim)
            .filter(|v| !v.is_empty());
        let base = if let Some(la) = local_appdata {
            PathBuf::from(la)
        } else {
            user_home_dir(env)?.join("AppData").join("Local")
        };
        Ok(base.join(format!("hermes{suffix}")))
    } else {
        Ok(user_home_dir(env)?.join(format!(".hermes{suffix}")))
    }
}

/// Strip a `<root>/profiles/<name>` suffix to recover `<root>`.
/// Mirrors `hermes_constants.py::profile_layout_root`.
pub fn profile_layout_root(path: &Path) -> PathBuf {
    let norm = normalize_lexical(path);
    if let Some(parent) = norm.parent()
        && parent.file_name().and_then(|n| n.to_str()) == Some("profiles")
        && let Some(grandparent) = parent.parent()
    {
        return grandparent.to_path_buf();
    }
    path.to_path_buf()
}

/// Extract `<name>` from `<root>/profiles/<name>`, or `None`.
/// Mirrors `hermes_constants.py::profile_layout_name`.
pub fn profile_layout_name(path: &Path) -> Option<String> {
    let norm = normalize_lexical(path);
    let parent = norm.parent()?;
    if parent.file_name().and_then(|n| n.to_str()) == Some("profiles") {
        norm.file_name()
            .and_then(|n| n.to_str())
            .map(ToOwned::to_owned)
    } else {
        None
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    out
}

fn user_home_dir(env: &HashMap<String, String>) -> Result<PathBuf> {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    if let Some(val) = get_env_ci(env, key)
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        return Ok(PathBuf::from(val));
    }
    if let Some(val) = get_env_ci(env, "HOME")
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        return Ok(PathBuf::from(val));
    }
    Err(HermesError::Path(
        "could not determine user home directory from environment".to_string(),
    ))
}

fn expand_home_str(raw: &str, env: &HashMap<String, String>) -> PathBuf {
    if raw == "~" {
        if let Ok(h) = user_home_dir(env) {
            return h;
        }
    } else if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\"))
        && let Ok(h) = user_home_dir(env)
    {
        return h.join(rest);
    }
    PathBuf::from(raw)
}

fn get_env_ci<'a>(env: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    if let Some(v) = env.get(key) {
        return Some(v.as_str());
    }
    if cfg!(windows) {
        let upper = key.to_ascii_uppercase();
        env.iter()
            .find(|(k, _)| k.to_ascii_uppercase() == upper)
            .map(|(_, v)| v.as_str())
    } else {
        None
    }
}
