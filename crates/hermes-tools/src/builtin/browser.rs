//! `browser` toolset: `browser_exec`, `browser_cdp`, `browser_dialog`, `browser_vault`.
//! Native Rust Chrome DevTools Protocol (CDP) WebSocket client via `tokio-tungstenite`
//! plus domain-scoped `BrowserVaultStore`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use hermes_types::Result;
use hermes_types::traits::{Tool, ToolContext};
use hermes_types::wire::{ToolDefinition, ToolResult};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

/// Shared Chrome DevTools Protocol (CDP) WebSocket session configuration.
pub struct BrowserCdpConfig {
    pub ws_url: Mutex<Option<String>>,
    next_id: AtomicU64,
}

impl BrowserCdpConfig {
    pub fn new(ws_url: Option<String>) -> Self {
        Self {
            ws_url: Mutex::new(ws_url),
            next_id: AtomicU64::new(1),
        }
    }

    pub fn resolve_ws_url(&self, args: &Value) -> Option<String> {
        args.get("ws_url")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| self.ws_url.lock().clone())
            .or_else(|| {
                std::env::var("HERMES_BROWSER_CDP_URL")
                    .ok()
                    .filter(|s| !s.is_empty())
            })
    }

    /// Returns `false` if `HERMES_BROWSER_AUTO_LAUNCH` is explicitly disabled (`false`/`0`/`no`/`off`).
    pub fn is_auto_launch_enabled() -> bool {
        !std::env::var("HERMES_BROWSER_AUTO_LAUNCH")
            .ok()
            .is_some_and(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "0" | "false" | "no" | "off"
                )
            })
    }

    /// Detect an installed local Chrome, Edge, or Chromium binary on Windows, macOS, or Linux (Wave 5 Bug #3).
    pub fn detect_local_browser_binary() -> Option<PathBuf> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if cfg!(windows) {
            candidates.push(PathBuf::from(
                r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            ));
            candidates.push(PathBuf::from(
                r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
            ));
            if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
                candidates.push(
                    PathBuf::from(local_app)
                        .join("Google")
                        .join("Chrome")
                        .join("Application")
                        .join("chrome.exe"),
                );
            }
            candidates.push(PathBuf::from(
                r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            ));
            candidates.push(PathBuf::from(
                r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            ));
        } else if cfg!(target_os = "macos") {
            candidates.push(PathBuf::from(
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            ));
            candidates.push(PathBuf::from(
                "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            ));
            candidates.push(PathBuf::from(
                "/Applications/Chromium.app/Contents/MacOS/Chromium",
            ));
        } else {
            for bin in [
                "/usr/bin/google-chrome",
                "/usr/bin/google-chrome-stable",
                "/usr/bin/chromium",
                "/usr/bin/chromium-browser",
                "/usr/bin/microsoft-edge",
            ] {
                candidates.push(PathBuf::from(bin));
            }
        }
        candidates.into_iter().find(|p| p.is_file())
    }

    /// Ensure a usable CDP WebSocket URL: uses explicit `ws_url`/`HERMES_BROWSER_CDP_URL`,
    /// probes `http://127.0.0.1:9222/json/version`, or auto-launches a detached Chrome/Edge
    /// instance with a persistent `<HERMES_HOME>/chrome-profile` (Wave 5 Bug #3).
    pub async fn ensure_ws_url(&self, args: &Value) -> std::result::Result<String, String> {
        if let Some(explicit) = self.resolve_ws_url(args) {
            return self.discover_ws_url(&explicit).await;
        }
        const DEFAULT_CDP_HTTP: &str = "http://127.0.0.1:9222";
        if let Ok(ws) = self.discover_ws_url(DEFAULT_CDP_HTTP).await {
            *self.ws_url.lock() = Some(ws.clone());
            return Ok(ws);
        }
        if !Self::is_auto_launch_enabled() {
            return Err(
                "no CDP WebSocket URL configured and HERMES_BROWSER_AUTO_LAUNCH=false (set HERMES_BROWSER_CDP_URL or pass ws_url)".to_string(),
            );
        }
        let Some(browser_bin) = Self::detect_local_browser_binary() else {
            return Err(
                "no CDP WebSocket URL configured and no local Chrome/Edge/Chromium binary found (set HERMES_BROWSER_CDP_URL)".to_string(),
            );
        };
        let profile_dir = hermes_types::paths::HermesPaths::resolve(None)
            .map(|p| p.home().join("chrome-profile"))
            .unwrap_or_else(|_| std::env::temp_dir().join("hermes-chrome-profile"));
        let _ = std::fs::create_dir_all(&profile_dir);

        let mut cmd = std::process::Command::new(&browser_bin);
        cmd.arg("--remote-debugging-port=9222")
            .arg(format!("--user-data-dir={}", profile_dir.display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        cmd.spawn().map_err(|e| {
            format!(
                "failed to auto-launch browser '{}': {e}",
                browser_bin.display()
            )
        })?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        while tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(250)).await;
            if let Ok(ws) = self.discover_ws_url(DEFAULT_CDP_HTTP).await {
                *self.ws_url.lock() = Some(ws.clone());
                return Ok(ws);
            }
        }
        Err(format!(
            "auto-launched '{}' on port 9222, but CDP endpoint did not become ready within 6s",
            browser_bin.display()
        ))
    }

    /// Resolve an HTTP(S) Chrome DevTools URL (e.g. `http://127.0.0.1:9222`) into its
    /// current `webSocketDebuggerUrl` via `GET <base>/json/version` (Wave 3 Bug #10).
    pub async fn discover_ws_url(&self, raw_url: &str) -> std::result::Result<String, String> {
        let trimmed = raw_url.trim();
        if trimmed.starts_with("ws://") || trimmed.starts_with("wss://") {
            return Ok(trimmed.to_string());
        }
        if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
            return Ok(trimmed.to_string());
        }
        let version_url = format!("{}/json/version", trimmed.trim_end_matches('/'));
        let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(10));
        if trimmed.contains("127.0.0.1")
            || trimmed.contains("localhost")
            || trimmed.contains("[::1]")
        {
            builder = builder.no_proxy();
        }
        let client = builder
            .build()
            .map_err(|e| format!("failed to build CDP HTTP client: {e}"))?;
        let resp = client
            .get(&version_url)
            .send()
            .await
            .map_err(|e| format!("CDP discovery GET '{version_url}' failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "CDP discovery GET '{version_url}' returned HTTP {}",
                resp.status()
            ));
        }
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("CDP discovery JSON parse failed: {e}"))?;
        body.get("webSocketDebuggerUrl")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                format!("CDP discovery response at '{version_url}' missing 'webSocketDebuggerUrl'")
            })
    }

    /// Execute a single CDP JSON-RPC command over WebSocket and return the `result` payload.
    pub async fn send_command(
        &self,
        ws_url: &str,
        method: &str,
        params: Value,
    ) -> std::result::Result<Value, String> {
        let resolved_ws = self.discover_ws_url(ws_url).await?;
        let (mut ws, _) =
            tokio::time::timeout(Duration::from_secs(15), connect_async(&resolved_ws))
                .await
                .map_err(|_| format!("CDP WebSocket connect to '{resolved_ws}' timed out"))?
                .map_err(|e| format!("CDP WebSocket connect failed: {e}"))?;

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        ws.send(WsMessage::Text(req.to_string().into()))
            .await
            .map_err(|e| format!("CDP send failed: {e}"))?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while let Ok(Some(msg)) = tokio::time::timeout_at(deadline, ws.next()).await {
            let msg = msg.map_err(|e| format!("CDP read error: {e}"))?;
            if let WsMessage::Text(text) = msg
                && let Ok(val) = serde_json::from_str::<Value>(&text)
                && val.get("id").and_then(Value::as_u64) == Some(id)
            {
                let _ = ws.close(None).await;
                if let Some(err) = val.get("error") {
                    return Err(format!("CDP error: {err}"));
                }
                return Ok(val.get("result").cloned().unwrap_or(Value::Null));
            }
        }
        Err(format!(
            "CDP command '{method}' timed out waiting for response"
        ))
    }
}

/// `browser_cdp` tool: send a raw Chrome DevTools Protocol command over WebSocket.
pub struct BrowserCdpTool {
    cdp: Arc<BrowserCdpConfig>,
}

impl BrowserCdpTool {
    pub fn new(cdp: Arc<BrowserCdpConfig>) -> Self {
        Self { cdp }
    }
}

#[async_trait]
impl Tool for BrowserCdpTool {
    fn name(&self) -> &str {
        "browser_cdp"
    }

    fn toolset(&self) -> &str {
        "browser"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_cdp".to_string(),
            description: "Send a raw Chrome DevTools Protocol (CDP) command over WebSocket."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "method": { "type": "string", "description": "CDP method (e.g. 'Page.navigate', 'Runtime.evaluate')" },
                    "params": { "type": "object", "description": "Optional CDP parameters object" },
                    "ws_url": { "type": "string", "description": "Optional CDP WebSocket URL override" }
                },
                "required": ["method"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolResult> {
        let Some(method) = args.get("method").and_then(Value::as_str) else {
            return Ok(ToolResult::error("missing required parameter `method`"));
        };
        let ws_url = match self.cdp.ensure_ws_url(&args).await {
            Ok(u) => u,
            Err(e) => return Ok(ToolResult::error(e)),
        };
        let params = args.get("params").cloned().unwrap_or_else(|| json!({}));
        match self.cdp.send_command(&ws_url, method, params).await {
            Ok(res) => Ok(ToolResult::text(res.to_string())),
            Err(e) => Ok(ToolResult::error(e)),
        }
    }
}

/// `browser_exec` tool: evaluate JavaScript expression or navigate via CDP.
pub struct BrowserExecTool {
    cdp: Arc<BrowserCdpConfig>,
}

impl BrowserExecTool {
    pub fn new(cdp: Arc<BrowserCdpConfig>) -> Self {
        Self { cdp }
    }
}

#[async_trait]
impl Tool for BrowserExecTool {
    fn name(&self) -> &str {
        "browser_exec"
    }

    fn toolset(&self) -> &str {
        "browser"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_exec".to_string(),
            description: "Drive a browser over CDP: navigate to a URL and/or evaluate JavaScript in the page.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Optional URL to navigate to first" },
                    "expression": { "type": "string", "description": "JavaScript expression to evaluate via Runtime.evaluate" },
                    "ws_url": { "type": "string", "description": "Optional CDP WebSocket URL override" }
                }
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolResult> {
        let ws_url = match self.cdp.ensure_ws_url(&args).await {
            Ok(u) => u,
            Err(e) => return Ok(ToolResult::error(e)),
        };
        let mut out = json!({ "status": "ok" });
        if let Some(url) = args.get("url").and_then(Value::as_str) {
            match self
                .cdp
                .send_command(&ws_url, "Page.navigate", json!({ "url": url }))
                .await
            {
                Ok(res) => out["navigate"] = res,
                Err(e) => return Ok(ToolResult::error(e)),
            }
        }
        if let Some(expr) = args
            .get("expression")
            .or_else(|| args.get("code"))
            .and_then(Value::as_str)
        {
            match self
                .cdp
                .send_command(
                    &ws_url,
                    "Runtime.evaluate",
                    json!({ "expression": expr, "returnByValue": true, "awaitPromise": true }),
                )
                .await
            {
                Ok(res) => out["evaluate"] = res,
                Err(e) => return Ok(ToolResult::error(e)),
            }
        }
        Ok(ToolResult::text(out.to_string()))
    }
}

/// `browser_dialog` tool: accept or dismiss a JavaScript alert/confirm/prompt dialog over CDP.
pub struct BrowserDialogTool {
    cdp: Arc<BrowserCdpConfig>,
}

impl BrowserDialogTool {
    pub fn new(cdp: Arc<BrowserCdpConfig>) -> Self {
        Self { cdp }
    }
}

#[async_trait]
impl Tool for BrowserDialogTool {
    fn name(&self) -> &str {
        "browser_dialog"
    }

    fn toolset(&self) -> &str {
        "browser"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_dialog".to_string(),
            description:
                "Handle an open browser JavaScript dialog (accept/dismiss + optional promptText)."
                    .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "accept": { "type": "boolean", "description": "True to accept, false to dismiss" },
                    "prompt_text": { "type": "string", "description": "Optional text for prompt() dialogs" },
                    "ws_url": { "type": "string" }
                },
                "required": ["accept"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolResult> {
        let accept = args.get("accept").and_then(Value::as_bool).unwrap_or(true);
        let ws_url = match self.cdp.ensure_ws_url(&args).await {
            Ok(u) => u,
            Err(e) => return Ok(ToolResult::error(e)),
        };
        let mut params = json!({ "accept": accept });
        if let Some(pt) = args.get("prompt_text").and_then(Value::as_str) {
            params["promptText"] = json!(pt);
        }
        match self
            .cdp
            .send_command(&ws_url, "Page.handleJavaScriptDialog", params)
            .await
        {
            Ok(res) => Ok(ToolResult::text(
                json!({ "status": "ok", "result": res }).to_string(),
            )),
            Err(e) => Ok(ToolResult::error(e)),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct VaultEntry {
    domain: String,
    username: String,
    secret_cipher_hex: String,
}

/// Domain-scoped encrypted credential store for `browser_vault`.
pub struct BrowserVaultStore {
    path: PathBuf,
    key: [u8; 32],
    lock: Mutex<()>,
}

impl BrowserVaultStore {
    pub fn new(path: PathBuf, passphrase: &str) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"hermes-browser-vault-v1:");
        hasher.update(passphrase.as_bytes());
        let key: [u8; 32] = hasher.finalize().into();
        Self {
            path,
            key,
            lock: Mutex::new(()),
        }
    }

    fn xor_stream(&self, domain: &str, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len());
        let mut counter = 0u64;
        let mut idx = 0usize;
        while idx < data.len() {
            let mut h = Sha256::new();
            h.update(self.key);
            h.update(domain.as_bytes());
            h.update(counter.to_le_bytes());
            let block = h.finalize();
            for &kb in block.iter() {
                if idx >= data.len() {
                    break;
                }
                out.push(data[idx] ^ kb);
                idx += 1;
            }
            counter += 1;
        }
        out
    }

    fn load_map(&self) -> BTreeMap<String, VaultEntry> {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    fn save_map(&self, map: &BTreeMap<String, VaultEntry>) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(
            &self.path,
            serde_json::to_string_pretty(map).unwrap_or_default(),
        )
    }
}

/// `browser_vault` tool: domain-scoped credential vault (never exposes raw secrets in list).
pub struct BrowserVaultTool {
    vault: Arc<BrowserVaultStore>,
}

impl BrowserVaultTool {
    pub fn new(vault: Arc<BrowserVaultStore>) -> Self {
        Self { vault }
    }
}

#[async_trait]
impl Tool for BrowserVaultTool {
    fn name(&self) -> &str {
        "browser_vault"
    }

    fn toolset(&self) -> &str {
        "browser"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_vault".to_string(),
            description: "Manage domain-scoped encrypted browser login credentials (list, store, delete, check).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "store", "delete", "check"] },
                    "domain": { "type": "string" },
                    "username": { "type": "string" },
                    "password": { "type": "string" }
                },
                "required": ["action"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolResult> {
        let Some(action) = args.get("action").and_then(Value::as_str) else {
            return Ok(ToolResult::error("missing required parameter `action`"));
        };
        let _guard = self.vault.lock.lock();
        let mut map = self.vault.load_map();

        match action {
            "list" => {
                let entries: Vec<Value> = map
                    .values()
                    .map(|e| json!({ "domain": e.domain, "username": e.username }))
                    .collect();
                Ok(ToolResult::text(
                    json!({ "count": entries.len(), "entries": entries }).to_string(),
                ))
            }
            "store" => {
                let Some(domain) = args.get("domain").and_then(Value::as_str) else {
                    return Ok(ToolResult::error("missing required parameter `domain`"));
                };
                let Some(username) = args.get("username").and_then(Value::as_str) else {
                    return Ok(ToolResult::error("missing required parameter `username`"));
                };
                let Some(password) = args.get("password").and_then(Value::as_str) else {
                    return Ok(ToolResult::error("missing required parameter `password`"));
                };
                let cipher = self.vault.xor_stream(domain, password.as_bytes());
                map.insert(
                    domain.to_ascii_lowercase(),
                    VaultEntry {
                        domain: domain.to_ascii_lowercase(),
                        username: username.to_string(),
                        secret_cipher_hex: hex::encode(cipher),
                    },
                );
                self.vault.save_map(&map)?;
                Ok(ToolResult::text(
                    json!({ "status": "stored", "domain": domain, "username": username })
                        .to_string(),
                ))
            }
            "check" => {
                let Some(domain) = args.get("domain").and_then(Value::as_str) else {
                    return Ok(ToolResult::error("missing required parameter `domain`"));
                };
                let key = domain.to_ascii_lowercase();
                let found = map.get(&key);
                Ok(ToolResult::text(
                    json!({
                        "domain": key,
                        "present": found.is_some(),
                        "username": found.map(|e| e.username.as_str()),
                    })
                    .to_string(),
                ))
            }
            "delete" => {
                let Some(domain) = args.get("domain").and_then(Value::as_str) else {
                    return Ok(ToolResult::error("missing required parameter `domain`"));
                };
                let removed = map.remove(&domain.to_ascii_lowercase()).is_some();
                self.vault.save_map(&map)?;
                Ok(ToolResult::text(
                    json!({ "status": if removed { "deleted" } else { "not_found" }, "domain": domain })
                        .to_string(),
                ))
            }
            other => Ok(ToolResult::error(format!(
                "unknown browser_vault action '{other}'"
            ))),
        }
    }
}
