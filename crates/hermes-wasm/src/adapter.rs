//! `WasmToolAdapter` (implements `hermes_types::traits::Tool`) and `WasmPluginLoader`.

use std::fs;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use hermes_types::Result as HermesResult;
use hermes_types::traits::{Tool, ToolContext};
use hermes_types::wire::{ToolDefinition, ToolResult};
use serde_json::Value;

use crate::manifest::WasmPluginManifest;
use crate::runtime::{WasmError, WasmResult, WasmSandboxRuntime};

/// Adapter wrapping a `WasmSandboxRuntime` as a first-class Hermes `Tool`.
pub struct WasmToolAdapter {
    runtime: WasmSandboxRuntime,
}

impl WasmToolAdapter {
    pub fn new(runtime: WasmSandboxRuntime) -> Self {
        Self { runtime }
    }

    pub fn from_bytes(wasm_bytes: &[u8], manifest: WasmPluginManifest) -> WasmResult<Self> {
        Ok(Self {
            runtime: WasmSandboxRuntime::from_bytes(wasm_bytes, manifest)?,
        })
    }

    pub fn from_manifest_file(manifest_path: &Path) -> WasmResult<Self> {
        let manifest = WasmPluginManifest::load_from_path(manifest_path)?;
        let runtime = WasmSandboxRuntime::from_file(manifest)?;
        Ok(Self { runtime })
    }

    pub fn manifest(&self) -> &WasmPluginManifest {
        self.runtime.manifest()
    }
}

#[async_trait]
impl Tool for WasmToolAdapter {
    fn name(&self) -> &str {
        &self.runtime.manifest().name
    }

    fn toolset(&self) -> &str {
        &self.runtime.manifest().toolset
    }

    fn definition(&self) -> ToolDefinition {
        let m = self.runtime.manifest();
        ToolDefinition {
            name: m.name.clone(),
            description: m.description.clone(),
            parameters: m.parameters.clone(),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        self.runtime.manifest().allowed_write_dirs.is_empty()
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> HermesResult<ToolResult> {
        let payload = args.to_string();
        match self.runtime.invoke(&payload).await {
            Ok(out) => Ok(ToolResult::text(out)),
            Err(err) => Ok(ToolResult::error(err.to_string())),
        }
    }
}

/// Discovery & loading helper for `~/.hermes/plugins/wasm/`.
pub struct WasmPluginLoader;

impl WasmPluginLoader {
    /// Discover all manifest files in `dir`:
    /// - `<dir>/<subdir>/manifest.{json,yaml,yml}`
    /// - `<dir>/*.wasm.{json,yaml,yml}`
    pub fn discover_manifests(dir: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let Ok(entries) = fs::read_dir(dir) else {
            return found;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                for candidate in ["manifest.json", "manifest.yaml", "manifest.yml"] {
                    let p = path.join(candidate);
                    if p.is_file() {
                        found.push(p);
                        break;
                    }
                }
            } else if path.is_file()
                && let Some(name) = path.file_name().and_then(|s| s.to_str())
                && (name.ends_with(".wasm.json")
                    || name.ends_with(".wasm.yaml")
                    || name.ends_with(".wasm.yml"))
            {
                found.push(path);
            }
        }
        found.sort();
        found
    }

    /// Load and compile all WASM plugins discovered under `dir`.
    pub fn load_dir(dir: &Path) -> Vec<Result<WasmToolAdapter, (PathBuf, WasmError)>> {
        Self::discover_manifests(dir)
            .into_iter()
            .map(|p| WasmToolAdapter::from_manifest_file(&p).map_err(|e| (p, e)))
            .collect()
    }
}
