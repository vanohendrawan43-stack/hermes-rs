//! WebAssembly plugin manifest and default-deny capability policy (`manifest.rs`, Fase 14).

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::runtime::{WasmError, WasmResult};

/// Default directory for WASM plugins under `HERMES_HOME`: `<home>/plugins/wasm`.
pub fn default_wasm_plugins_dir(hermes_home: &Path) -> PathBuf {
    hermes_home.join("plugins").join("wasm")
}

/// Capability-scoped manifest for a single WASM tool plugin (`manifest.json` or `manifest.yaml`).
///
/// All capability allowlists default to **empty (deny-all)**.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WasmPluginManifest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_parameters_schema")]
    pub parameters: Value,
    pub wasm_file: PathBuf,
    #[serde(default = "default_toolset")]
    pub toolset: String,
    #[serde(default = "default_max_memory_mb")]
    pub max_memory_mb: u64,
    #[serde(default = "default_max_fuel")]
    pub max_fuel: u64,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub allowed_read_dirs: Vec<PathBuf>,
    #[serde(default)]
    pub allowed_write_dirs: Vec<PathBuf>,
    #[serde(default)]
    pub allowed_http_hosts: Vec<String>,
    #[serde(default = "default_max_http_response_bytes")]
    pub max_http_response_bytes: usize,
}

fn default_parameters_schema() -> Value {
    json!({
        "type": "object",
        "properties": {}
    })
}

fn default_toolset() -> String {
    "wasm".to_string()
}

fn default_max_memory_mb() -> u64 {
    32
}

fn default_max_fuel() -> u64 {
    10_000_000
}

fn default_timeout_ms() -> u64 {
    5_000
}

fn default_max_http_response_bytes() -> usize {
    1_048_576
}

impl WasmPluginManifest {
    /// Load and validate a plugin manifest from JSON or YAML, resolving relative `wasm_file`
    /// against the manifest's parent directory.
    pub fn load_from_path(path: &Path) -> WasmResult<Self> {
        let raw = fs::read_to_string(path)?;
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let mut manifest: Self = if ext == "yaml" || ext == "yml" {
            serde_yml::from_str(&raw).map_err(|e| WasmError::Manifest(e.to_string()))?
        } else {
            serde_json::from_str(&raw).map_err(|e| WasmError::Manifest(e.to_string()))?
        };
        if manifest.wasm_file.is_relative()
            && let Some(parent) = path.parent()
        {
            manifest.wasm_file = parent.join(&manifest.wasm_file);
        }
        manifest.validate()?;
        Ok(manifest)
    }

    /// Validate manifest invariants (safe tool name, sane bounds).
    pub fn validate(&self) -> WasmResult<()> {
        if self.name.trim().is_empty()
            || !self
                .name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(WasmError::Manifest(format!(
                "invalid plugin name '{}': must match [a-zA-Z0-9_-]+",
                self.name
            )));
        }
        if self.max_memory_mb == 0 || self.max_memory_mb > 512 {
            return Err(WasmError::Manifest(format!(
                "max_memory_mb ({}) must be in 1..=512",
                self.max_memory_mb
            )));
        }
        if self.max_fuel == 0 {
            return Err(WasmError::Manifest("max_fuel must be > 0".to_string()));
        }
        if self.timeout_ms == 0 {
            return Err(WasmError::Manifest("timeout_ms must be > 0".to_string()));
        }
        Ok(())
    }
}

/// Enforce canonical path containment against `allowed_dirs` (blocks `..` traversal and symlinks
/// escaping allowed roots). Empty `allowed_dirs` always denies access.
pub fn check_path_allowed(
    target: &Path,
    allowed_dirs: &[PathBuf],
    for_write: bool,
) -> WasmResult<PathBuf> {
    if allowed_dirs.is_empty() {
        return Err(WasmError::CapabilityDenied(format!(
            "filesystem {} denied by default-deny policy: {}",
            if for_write { "write" } else { "read" },
            target.display()
        )));
    }

    // Reject explicit parent-dir components in write targets when file doesn't exist yet.
    let canonical_target = if !for_write || target.exists() {
        fs::canonicalize(target).map_err(|e| {
            WasmError::CapabilityDenied(format!("cannot resolve path '{}': {e}", target.display()))
        })?
    } else {
        let parent = target.parent().ok_or_else(|| {
            WasmError::CapabilityDenied(format!("path '{}' has no parent dir", target.display()))
        })?;
        let file_name = target.file_name().ok_or_else(|| {
            WasmError::CapabilityDenied(format!("path '{}' has no filename", target.display()))
        })?;
        if target
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(WasmError::CapabilityDenied(format!(
                "path traversal component rejected: '{}'",
                target.display()
            )));
        }
        let canon_parent = fs::canonicalize(parent).map_err(|e| {
            WasmError::CapabilityDenied(format!(
                "cannot resolve parent dir '{}': {e}",
                parent.display()
            ))
        })?;
        canon_parent.join(file_name)
    };

    for dir in allowed_dirs {
        if let Ok(canon_dir) = fs::canonicalize(dir)
            && canonical_target.starts_with(&canon_dir)
        {
            return Ok(canonical_target);
        }
    }

    Err(WasmError::CapabilityDenied(format!(
        "path '{}' is outside allowed {} directories",
        canonical_target.display(),
        if for_write { "write" } else { "read" }
    )))
}

/// Enforce HTTP host allowlist (`http` / `https` only). Empty `allowed_hosts` denies all requests.
/// Entries in `allowed_hosts` may be `host` (e.g. `"api.example.com"`, `"127.0.0.1"`) or
/// `host:port` (e.g. `"127.0.0.1:8080"`).
pub fn check_http_host_allowed(
    raw_url: &str,
    allowed_hosts: &[String],
) -> WasmResult<reqwest::Url> {
    if allowed_hosts.is_empty() {
        return Err(WasmError::CapabilityDenied(format!(
            "HTTP access denied by default-deny policy: {raw_url}"
        )));
    }
    let parsed = reqwest::Url::parse(raw_url)
        .map_err(|e| WasmError::CapabilityDenied(format!("invalid URL '{raw_url}': {e}")))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(WasmError::CapabilityDenied(format!(
                "disallowed URL scheme '{other}'"
            )));
        }
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| WasmError::CapabilityDenied(format!("URL has no host: {raw_url}")))?
        .to_ascii_lowercase();
    let host_port = parsed
        .port()
        .map(|p| format!("{host}:{p}"))
        .unwrap_or_else(|| host.clone());

    let allowed = allowed_hosts.iter().any(|entry| {
        let e = entry.trim().to_ascii_lowercase();
        e == host || e == host_port
    });
    if !allowed {
        return Err(WasmError::CapabilityDenied(format!(
            "HTTP host '{host_port}' is not in allowed_http_hosts"
        )));
    }
    Ok(parsed)
}
