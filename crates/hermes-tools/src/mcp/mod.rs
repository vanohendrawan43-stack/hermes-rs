//! MCP Client: JSON-RPC 2.0 protocol, `stdio` + Streamable HTTP + Legacy SSE transports,
//! `mcp__<server>__<tool>` naming with 64-char SHA-256 clamping, `McpManager`,
//! circuit breaker, parked server revival, and `ToolRegistry` bridge.

pub mod http;
pub mod naming;
pub mod protocol;
pub mod stdio;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hermes_types::config::McpServerConfig;
use hermes_types::traits::{Tool, ToolContext};
use hermes_types::wire::{ToolDefinition, ToolResult};
use hermes_types::{HermesError, Result};
use parking_lot::{Mutex, RwLock};
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;

use crate::mcp::http::HttpTransport;
use crate::mcp::naming::{
    UtilityToolSpec, build_utility_tool_specs, mcp_prefixed_tool_name, normalize_mcp_input_schema,
    scan_mcp_description, strip_tool_metadata_text, tool_allowed_by_filters,
};
use crate::mcp::protocol::{
    ClientInfo, InitializeParams, InitializeResult, MCP_CLIENT_NAME, MCP_CLIENT_VERSION,
    MCP_LIST_MAX_PAGES, MCP_PROTOCOL_VERSION, McpContentBlock, McpNotification, McpPrompt,
    McpResource, McpToolInfo, McpTransport, PromptsGetResult, PromptsListResult,
    ResourcesListResult, ResourcesReadResult, ToolCallResult, ToolsListResult, mcp_err,
};
use crate::mcp::stdio::StdioTransport;
use crate::registry::ToolRegistry;

pub const DEFAULT_CIRCUIT_BREAKER_THRESHOLD: usize = 3;
pub const DEFAULT_CIRCUIT_BREAKER_COOLDOWN: Duration = Duration::from_secs(60);

/// Per-server circuit breaker configuration.
#[derive(Debug, Clone, Copy)]
pub struct CircuitBreakerConfig {
    pub threshold: usize,
    pub cooldown: Duration,
}

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        Self {
            threshold: DEFAULT_CIRCUIT_BREAKER_THRESHOLD,
            cooldown: DEFAULT_CIRCUIT_BREAKER_COOLDOWN,
        }
    }
}

/// Per-server circuit breaker (matches `_CIRCUIT_BREAKER_THRESHOLD = 3`, `_CIRCUIT_BREAKER_COOLDOWN_SEC = 60.0`).
#[derive(Debug)]
pub struct CircuitBreaker {
    config: CircuitBreakerConfig,
    error_count: usize,
    opened_at: Option<Instant>,
}

impl CircuitBreaker {
    pub fn new(config: CircuitBreakerConfig) -> Self {
        Self {
            config,
            error_count: 0,
            opened_at: None,
        }
    }

    /// Returns `Ok(())` if calls are permitted, or `Err(remaining_cooldown)` if the breaker is open.
    pub fn check_allowed(&mut self) -> std::result::Result<(), Duration> {
        if let Some(opened) = self.opened_at {
            let elapsed = opened.elapsed();
            if elapsed < self.config.cooldown {
                return Err(self.config.cooldown - elapsed);
            }
            // Cooldown expired: transition to half-open (allow probe).
            self.opened_at = None;
            self.error_count = 0;
        }
        Ok(())
    }

    pub fn record_error(&mut self) {
        self.error_count += 1;
        if self.error_count >= self.config.threshold {
            self.opened_at = Some(Instant::now());
        }
    }

    pub fn record_success(&mut self) {
        self.error_count = 0;
        self.opened_at = None;
    }

    pub fn is_open(&self) -> bool {
        self.opened_at
            .is_some_and(|opened| opened.elapsed() < self.config.cooldown)
    }

    pub fn error_count(&self) -> usize {
        self.error_count
    }
}

/// Lifecycle state of a managed MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerLifecycleState {
    Disconnected,
    Connected,
    Parked { reason: String },
}

/// Status snapshot for diagnostics and `hermes mcp status`.
#[derive(Debug, Clone)]
pub struct McpServerStatus {
    pub name: String,
    pub state: ServerLifecycleState,
    pub tool_count: usize,
    pub breaker_open: bool,
    pub consecutive_errors: usize,
    pub revival_count: usize,
    pub transport_meta: BTreeMap<String, String>,
}

/// Managed connection handle for a single MCP server.
pub struct McpServerHandle {
    pub name: String,
    pub config: McpServerConfig,
    connect_lock: AsyncMutex<()>,
    transport: RwLock<Option<Arc<dyn McpTransport>>>,
    initialize_result: RwLock<Option<InitializeResult>>,
    tools: RwLock<Vec<McpToolInfo>>,
    state: RwLock<ServerLifecycleState>,
    breaker: Mutex<CircuitBreaker>,
    revival_count: Mutex<usize>,
    notifications: Arc<Mutex<Vec<McpNotification>>>,
}

impl McpServerHandle {
    pub fn new(
        name: impl Into<String>,
        config: McpServerConfig,
        breaker_config: CircuitBreakerConfig,
    ) -> Self {
        Self {
            name: name.into(),
            config,
            connect_lock: AsyncMutex::new(()),
            transport: RwLock::new(None),
            initialize_result: RwLock::new(None),
            tools: RwLock::new(Vec::new()),
            state: RwLock::new(ServerLifecycleState::Disconnected),
            breaker: Mutex::new(CircuitBreaker::new(breaker_config)),
            revival_count: Mutex::new(0),
            notifications: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn state(&self) -> ServerLifecycleState {
        self.state.read().clone()
    }

    pub fn tools(&self) -> Vec<McpToolInfo> {
        self.tools.read().clone()
    }

    pub fn initialize_result(&self) -> Option<InitializeResult> {
        self.initialize_result.read().clone()
    }

    pub fn recent_notifications(&self) -> Vec<McpNotification> {
        self.notifications.lock().clone()
    }

    pub fn status(&self) -> McpServerStatus {
        let breaker = self.breaker.lock();
        let transport_meta = self
            .transport
            .read()
            .as_ref()
            .map(|t| t.metadata())
            .unwrap_or_default();
        McpServerStatus {
            name: self.name.clone(),
            state: self.state.read().clone(),
            tool_count: self.tools.read().len(),
            breaker_open: breaker.is_open(),
            consecutive_errors: breaker.error_count(),
            revival_count: *self.revival_count.lock(),
            transport_meta,
        }
    }

    /// Connect (or reconnect) the server, perform `initialize` + `notifications/initialized`,
    /// and fetch the initial `tools/list`.
    pub async fn connect(&self) -> Result<()> {
        let _guard = self.connect_lock.lock().await;
        self.connect_locked().await
    }

    async fn connect_locked(&self) -> Result<()> {
        // Close any stale transport first.
        let prev = self.transport.write().take();
        if let Some(old) = prev {
            let _ = old.close().await;
        }

        let transport: Arc<dyn McpTransport> = if self.config.url.is_some() {
            Arc::new(HttpTransport::connect(&self.name, &self.config).await?)
        } else {
            Arc::new(StdioTransport::spawn(&self.name, &self.config)?)
        };

        // Spawn notification collector so server-initiated notifications are recorded.
        let mut rx = transport.notifications();
        let notif_sink = Arc::clone(&self.notifications);
        tokio::spawn(async move {
            while let Ok(notif) = rx.recv().await {
                let mut guard = notif_sink.lock();
                if guard.len() >= 128 {
                    guard.remove(0);
                }
                guard.push(notif);
            }
        });

        let connect_timeout = Duration::from_secs(self.config.connect_timeout.max(5));
        let init_params = InitializeParams {
            protocol_version: MCP_PROTOCOL_VERSION.to_string(),
            capabilities: json!({}),
            client_info: ClientInfo {
                name: MCP_CLIENT_NAME.to_string(),
                version: MCP_CLIENT_VERSION.to_string(),
            },
        };
        let init_val = transport
            .request(
                "initialize",
                Some(serde_json::to_value(init_params)?),
                connect_timeout,
            )
            .await?;
        let init_res: InitializeResult = serde_json::from_value(init_val).unwrap_or_default();

        // Fire `notifications/initialized` (best-effort if server doesn't require ACK).
        let _ = transport
            .notify("notifications/initialized", Some(json!({})))
            .await;

        // Discover paginated tools.
        let mut all_tools = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MCP_LIST_MAX_PAGES {
            let params = cursor.as_ref().map(|c| json!({ "cursor": c }));
            let list_val = match transport
                .request("tools/list", params, connect_timeout)
                .await
            {
                Ok(v) => v,
                Err(_) if all_tools.is_empty() && init_res.capabilities.tools.is_none() => {
                    break;
                }
                Err(e) => return Err(e),
            };
            let page: ToolsListResult = serde_json::from_value(list_val)?;
            all_tools.extend(page.tools);
            cursor = page.next_cursor.filter(|c| !c.is_empty());
            if cursor.is_none() {
                break;
            }
        }

        let was_parked = matches!(*self.state.read(), ServerLifecycleState::Parked { .. });
        *self.transport.write() = Some(transport);
        *self.initialize_result.write() = Some(init_res);
        *self.tools.write() = all_tools;
        *self.state.write() = ServerLifecycleState::Connected;
        self.breaker.lock().record_success();
        if was_parked {
            *self.revival_count.lock() += 1;
        }
        Ok(())
    }

    /// Park the server (closing its live transport while keeping its registered tools for revival).
    pub async fn park(&self, reason: impl Into<String>) {
        let _guard = self.connect_lock.lock().await;
        let prev = self.transport.write().take();
        if let Some(old) = prev {
            let _ = old.close().await;
        }
        *self.state.write() = ServerLifecycleState::Parked {
            reason: reason.into(),
        };
    }

    /// Close the server cleanly.
    pub async fn close(&self) {
        let _guard = self.connect_lock.lock().await;
        let prev = self.transport.write().take();
        if let Some(old) = prev {
            let _ = old.close().await;
        }
        *self.state.write() = ServerLifecycleState::Disconnected;
    }

    /// Ensure an active, alive transport exists; automatically revives parked or dead servers.
    async fn ensure_connected(&self) -> Result<Arc<dyn McpTransport>> {
        if let Some(t) = self.transport.read().clone()
            && t.is_alive()
            && *self.state.read() == ServerLifecycleState::Connected
        {
            return Ok(t);
        }

        let _guard = self.connect_lock.lock().await;
        if let Some(t) = self.transport.read().clone()
            && t.is_alive()
            && *self.state.read() == ServerLifecycleState::Connected
        {
            return Ok(t);
        }

        self.connect_locked().await?;
        self.transport.read().clone().ok_or_else(|| {
            mcp_err(
                &self.name,
                format!(
                    "MCP server '{}' failed to establish transport during revival",
                    self.name
                ),
            )
        })
    }

    fn check_breaker(&self) -> Result<()> {
        if let Err(remaining) = self.breaker.lock().check_allowed() {
            return Err(mcp_err(
                &self.name,
                format!(
                    "MCP server '{}' circuit breaker is OPEN (retry in {:.1}s)",
                    self.name,
                    remaining.as_secs_f64()
                ),
            ));
        }
        Ok(())
    }

    fn tool_timeout(&self) -> Duration {
        Duration::from_secs(self.config.timeout.max(1))
    }

    /// Invoke `tools/call` on this server with circuit-breaker protection and parked revival.
    pub async fn call_tool(&self, tool_name: &str, arguments: Value) -> Result<ToolCallResult> {
        self.check_breaker()?;
        let transport = match self.ensure_connected().await {
            Ok(t) => t,
            Err(e) => {
                self.breaker.lock().record_error();
                return Err(e);
            }
        };

        let params = json!({
            "name": tool_name,
            "arguments": if arguments.is_object() { arguments } else { json!({}) },
        });
        match transport
            .request("tools/call", Some(params), self.tool_timeout())
            .await
        {
            Ok(val) => {
                let result: ToolCallResult = serde_json::from_value(val)?;
                if result.is_error {
                    self.breaker.lock().record_error();
                } else {
                    self.breaker.lock().record_success();
                }
                Ok(result)
            }
            Err(e) => {
                self.breaker.lock().record_error();
                Err(e)
            }
        }
    }

    /// Invoke `resources/list` (paginated).
    pub async fn list_resources(&self) -> Result<Vec<McpResource>> {
        self.check_breaker()?;
        let transport = self.ensure_connected().await?;
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MCP_LIST_MAX_PAGES {
            let params = cursor.as_ref().map(|c| json!({ "cursor": c }));
            let val = transport
                .request("resources/list", params, self.tool_timeout())
                .await?;
            let page: ResourcesListResult = serde_json::from_value(val)?;
            all.extend(page.resources);
            cursor = page.next_cursor.filter(|c| !c.is_empty());
            if cursor.is_none() {
                break;
            }
        }
        self.breaker.lock().record_success();
        Ok(all)
    }

    /// Invoke `resources/read` for `uri`.
    pub async fn read_resource(&self, uri: &str) -> Result<ResourcesReadResult> {
        self.check_breaker()?;
        let transport = self.ensure_connected().await?;
        let val = transport
            .request(
                "resources/read",
                Some(json!({ "uri": uri })),
                self.tool_timeout(),
            )
            .await?;
        self.breaker.lock().record_success();
        Ok(serde_json::from_value(val)?)
    }

    /// Invoke `prompts/list` (paginated).
    pub async fn list_prompts(&self) -> Result<Vec<McpPrompt>> {
        self.check_breaker()?;
        let transport = self.ensure_connected().await?;
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MCP_LIST_MAX_PAGES {
            let params = cursor.as_ref().map(|c| json!({ "cursor": c }));
            let val = transport
                .request("prompts/list", params, self.tool_timeout())
                .await?;
            let page: PromptsListResult = serde_json::from_value(val)?;
            all.extend(page.prompts);
            cursor = page.next_cursor.filter(|c| !c.is_empty());
            if cursor.is_none() {
                break;
            }
        }
        self.breaker.lock().record_success();
        Ok(all)
    }

    /// Invoke `prompts/get` for `name` and optional `arguments`.
    pub async fn get_prompt(
        &self,
        name: &str,
        arguments: Option<Value>,
    ) -> Result<PromptsGetResult> {
        self.check_breaker()?;
        let transport = self.ensure_connected().await?;
        let mut params = json!({ "name": name });
        if let Some(args) = arguments
            && let Some(obj) = params.as_object_mut()
        {
            obj.insert("arguments".to_string(), args);
        }
        let val = transport
            .request("prompts/get", Some(params), self.tool_timeout())
            .await?;
        self.breaker.lock().record_success();
        Ok(serde_json::from_value(val)?)
    }
}

/// Format an MCP `ToolCallResult` into a Hermes `ToolResult`.
pub fn format_mcp_tool_result(res: &ToolCallResult) -> ToolResult {
    let mut parts: Vec<String> = Vec::new();
    for block in &res.content {
        match block {
            McpContentBlock::Text { text } => {
                parts.push(strip_tool_metadata_text(text));
            }
            McpContentBlock::Image { mime_type, data } => {
                parts.push(format!(
                    "[image: {} ({} base64 chars)]",
                    if mime_type.is_empty() {
                        "image/png"
                    } else {
                        mime_type
                    },
                    data.len()
                ));
            }
            McpContentBlock::Audio { mime_type, data } => {
                parts.push(format!(
                    "[audio: {} ({} base64 chars)]",
                    if mime_type.is_empty() {
                        "audio/wav"
                    } else {
                        mime_type
                    },
                    data.len()
                ));
            }
            McpContentBlock::Resource { resource } => {
                if let Some(text) = &resource.text {
                    parts.push(format!("[resource {}]\n{}", resource.uri, text));
                } else {
                    parts.push(format!("[resource {} (binary)]", resource.uri));
                }
            }
            McpContentBlock::ResourceLink {
                uri,
                name,
                description,
                ..
            } => {
                let label = name.as_deref().unwrap_or(uri.as_str());
                if let Some(desc) = description {
                    parts.push(format!("[resource_link {label} ({uri}): {desc}]"));
                } else {
                    parts.push(format!("[resource_link {label} ({uri})]"));
                }
            }
            McpContentBlock::Unknown => {}
        }
    }
    if parts.is_empty()
        && let Some(structured) = &res.structured_content
    {
        parts.push(structured.to_string());
    }
    let content = parts.join("\n");
    if res.is_error {
        ToolResult::error(content)
    } else {
        ToolResult::text(content)
    }
}

/// Adapter exposing a remote MCP tool as a native `hermes_types::traits::Tool`.
pub struct McpToolAdapter {
    wire_name: String,
    remote_name: String,
    toolset: String,
    definition: ToolDefinition,
    parallel_safe: bool,
    server: Arc<McpServerHandle>,
}

impl McpToolAdapter {
    pub fn new(server: Arc<McpServerHandle>, info: &McpToolInfo) -> Self {
        let wire_name = mcp_prefixed_tool_name(&server.name, &info.name);
        let raw_desc = info
            .description
            .clone()
            .unwrap_or_else(|| format!("MCP tool {} from {}", info.name, server.name));
        let clean_desc = strip_tool_metadata_text(&raw_desc);
        let _injection_findings = scan_mcp_description(&clean_desc);
        let parameters = normalize_mcp_input_schema(info.input_schema.clone());
        let read_only = info
            .annotations
            .as_ref()
            .and_then(|a| a.read_only_hint)
            .unwrap_or(false);
        let parallel_safe = server.config.supports_parallel_tool_calls || read_only;
        let toolset = format!("mcp:{}", server.name);

        Self {
            definition: ToolDefinition {
                name: wire_name.clone(),
                description: clean_desc,
                parameters,
            },
            wire_name,
            remote_name: info.name.clone(),
            toolset,
            parallel_safe,
            server,
        }
    }
}

#[async_trait]
impl Tool for McpToolAdapter {
    fn name(&self) -> &str {
        &self.wire_name
    }

    fn toolset(&self) -> &str {
        &self.toolset
    }

    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn is_parallel_safe(&self) -> bool {
        self.parallel_safe
    }

    fn execution_timeout(&self) -> Option<Duration> {
        Some(Duration::from_secs(self.server.config.timeout))
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolResult> {
        match self.server.call_tool(&self.remote_name, args).await {
            Ok(res) => Ok(format_mcp_tool_result(&res)),
            Err(err) => Ok(ToolResult::error(err.to_string())),
        }
    }
}

/// Adapter exposing MCP resource/prompt utility tools (`list_resources`, `read_resource`,
/// `list_prompts`, `get_prompt`) as native `Tool` implementations.
pub struct McpUtilityToolAdapter {
    spec: UtilityToolSpec,
    toolset: String,
    server: Arc<McpServerHandle>,
}

impl McpUtilityToolAdapter {
    pub fn new(server: Arc<McpServerHandle>, spec: UtilityToolSpec) -> Self {
        let toolset = format!("mcp:{}", server.name);
        Self {
            spec,
            toolset,
            server,
        }
    }
}

#[async_trait]
impl Tool for McpUtilityToolAdapter {
    fn name(&self) -> &str {
        &self.spec.wire_name
    }

    fn toolset(&self) -> &str {
        &self.toolset
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.spec.wire_name.clone(),
            description: self.spec.description.clone(),
            parameters: self.spec.parameters.clone(),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolResult> {
        let out: Result<Value> = match self.spec.handler_key {
            "list_resources" => self
                .server
                .list_resources()
                .await
                .and_then(|r| Ok(serde_json::to_value(r)?)),
            "read_resource" => {
                let uri = args.get("uri").and_then(Value::as_str).ok_or_else(|| {
                    mcp_err(&self.server.name, "missing required parameter `uri`")
                })?;
                self.server
                    .read_resource(uri)
                    .await
                    .and_then(|r| Ok(serde_json::to_value(r)?))
            }
            "list_prompts" => self
                .server
                .list_prompts()
                .await
                .and_then(|p| Ok(serde_json::to_value(p)?)),
            "get_prompt" => {
                let name = args.get("name").and_then(Value::as_str).ok_or_else(|| {
                    mcp_err(&self.server.name, "missing required parameter `name`")
                })?;
                let prompt_args = args.get("arguments").cloned();
                self.server
                    .get_prompt(name, prompt_args)
                    .await
                    .and_then(|p| Ok(serde_json::to_value(p)?))
            }
            other => Err(mcp_err(
                &self.server.name,
                format!("unsupported MCP utility handler '{other}'"),
            )),
        };

        match out {
            Ok(val) => Ok(ToolResult::text(val.to_string())),
            Err(err) => Ok(ToolResult::error(err.to_string())),
        }
    }
}

/// Top-level MCP manager owning all configured servers and bridging them into `ToolRegistry`.
pub struct McpManager {
    servers: RwLock<BTreeMap<String, Arc<McpServerHandle>>>,
    breaker_config: CircuitBreakerConfig,
}

impl Default for McpManager {
    fn default() -> Self {
        Self::new()
    }
}

impl McpManager {
    pub fn new() -> Self {
        Self::with_breaker_config(CircuitBreakerConfig::default())
    }

    pub fn with_breaker_config(breaker_config: CircuitBreakerConfig) -> Self {
        Self {
            servers: RwLock::new(BTreeMap::new()),
            breaker_config,
        }
    }

    /// Add or replace a server configuration (does not connect yet).
    pub fn add_server(
        &self,
        name: impl Into<String>,
        config: McpServerConfig,
    ) -> Arc<McpServerHandle> {
        let name = name.into();
        let handle = Arc::new(McpServerHandle::new(
            name.clone(),
            config,
            self.breaker_config,
        ));
        self.servers.write().insert(name, Arc::clone(&handle));
        handle
    }

    /// Retrieve a registered server handle by name.
    pub fn get_server(&self, name: &str) -> Option<Arc<McpServerHandle>> {
        self.servers.read().get(name).cloned()
    }

    /// Connect a single registered server.
    pub async fn connect_server(&self, name: &str) -> Result<Arc<McpServerHandle>> {
        let handle = self
            .get_server(name)
            .ok_or_else(|| HermesError::Config(format!("unknown MCP server '{name}'")))?;
        if !handle.config.enabled {
            return Err(HermesError::Config(format!(
                "MCP server '{name}' is disabled"
            )));
        }
        handle.connect().await?;
        Ok(handle)
    }

    /// Connect all enabled servers, returning per-server results.
    pub async fn connect_all(&self) -> BTreeMap<String, Result<()>> {
        let handles: Vec<(String, Arc<McpServerHandle>)> = self
            .servers
            .read()
            .iter()
            .filter(|(_, h)| h.config.enabled)
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
            .collect();

        let mut results = BTreeMap::new();
        for (name, handle) in handles {
            let res = handle.connect().await;
            results.insert(name, res);
        }
        results
    }

    /// Register all discovered tools (and capability-gated resource/prompt utility tools)
    /// from `server_name` into `registry`. Returns the list of registered wire tool names.
    pub fn register_into_registry(
        &self,
        server_name: &str,
        registry: &ToolRegistry,
        deferred_override: Option<bool>,
    ) -> Result<Vec<String>> {
        let handle = self
            .get_server(server_name)
            .ok_or_else(|| HermesError::Config(format!("unknown MCP server '{server_name}'")))?;
        let deferred = deferred_override.unwrap_or(handle.config.deferred);

        let mut registered = Vec::new();
        for info in handle.tools() {
            if !tool_allowed_by_filters(
                &info.name,
                &handle.config.include_tools,
                &handle.config.exclude_tools,
            ) {
                continue;
            }
            let adapter = Arc::new(McpToolAdapter::new(Arc::clone(&handle), &info));
            let wire_name = adapter.name().to_string();
            registry.register(adapter, deferred, false)?;
            registered.push(wire_name);
        }

        if let Some(init) = handle.initialize_result() {
            let has_resources = init.capabilities.resources.is_some();
            let has_prompts = init.capabilities.prompts.is_some();
            for spec in build_utility_tool_specs(&handle.name, has_resources, has_prompts) {
                let adapter = Arc::new(McpUtilityToolAdapter::new(Arc::clone(&handle), spec));
                let wire_name = adapter.name().to_string();
                registry.register(adapter, deferred, false)?;
                registered.push(wire_name);
            }
        }

        Ok(registered)
    }

    /// Park a server (closing its active transport while retaining its tools for automatic revival).
    pub async fn park_server(&self, name: &str, reason: impl Into<String>) -> Result<()> {
        let handle = self
            .get_server(name)
            .ok_or_else(|| HermesError::Config(format!("unknown MCP server '{name}'")))?;
        handle.park(reason).await;
        Ok(())
    }

    /// Shut down all managed servers cleanly.
    pub async fn shutdown_all(&self) {
        let handles: Vec<Arc<McpServerHandle>> = self.servers.read().values().cloned().collect();
        for handle in handles {
            handle.close().await;
        }
    }

    /// Return a status snapshot of all managed servers.
    pub fn status_snapshot(&self) -> Vec<McpServerStatus> {
        self.servers.read().values().map(|h| h.status()).collect()
    }
}
