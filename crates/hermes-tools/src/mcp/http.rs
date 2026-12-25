//! Streamable HTTP and Legacy SSE (+ automatic 404/405 fallback) MCP transports.
//!
//! Features:
//! - `Mcp-Session-Id` tracking across Streamable HTTP requests + `DELETE` teardown.
//! - Handles both single `application/json` and `text/event-stream` SSE responses.
//! - Custom headers, OAuth bearer token, mTLS client cert/key & CA cert, proxy config,
//!   and automatic loopback proxy bypass (`127.0.0.1`, `localhost`, `[::1]`).
//! - Explicit `sse` mode or automatic fallback from Streamable HTTP on 400/404/405/406/411.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use eventsource_stream::Eventsource;
use futures::StreamExt;
use hermes_types::config::McpServerConfig;
use hermes_types::{HermesError, Result};
use parking_lot::{Mutex, RwLock};
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;
use tokio::sync::{broadcast, oneshot};

use crate::mcp::protocol::{
    JsonRpcId, JsonRpcMessage, JsonRpcNotification, JsonRpcRequest, McpNotification, McpTransport,
    mcp_err,
};

const MCP_SESSION_ID_HEADER: &str = "mcp-session-id";
const STREAMABLE_REJECT_STATUSES: &[u16] = &[400, 404, 405, 406, 411];

/// Active wire protocol mode for an HTTP MCP connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpWireMode {
    StreamableHttp,
    LegacySse,
}

/// Returns true if `url` targets a loopback host (`localhost`, `127.0.0.1`, `[::1]`).
pub fn is_loopback_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
        .unwrap_or(&lower);
    let host_port = rest.split('/').next().unwrap_or("");
    let host = if host_port.starts_with('[') {
        host_port
            .split(']')
            .next()
            .unwrap_or("")
            .trim_start_matches('[')
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

/// Resolve a relative SSE `endpoint` URL against the base SSE stream URL.
pub fn resolve_endpoint_url(base_url: &str, endpoint: &str) -> String {
    let trimmed = endpoint.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return trimmed.to_string();
    }
    if let Ok(base) = reqwest::Url::parse(base_url)
        && let Ok(joined) = base.join(trimmed)
    {
        return joined.to_string();
    }
    if trimmed.starts_with('/') {
        let origin = base_url
            .find("://")
            .and_then(|idx| {
                let after = idx + 3;
                base_url[after..]
                    .find('/')
                    .map(|slash| &base_url[..after + slash])
            })
            .unwrap_or(base_url);
        format!("{origin}{trimmed}")
    } else {
        format!("{}/{}", base_url.trim_end_matches('/'), trimmed)
    }
}

/// Build a configured `reqwest::Client` with loopback proxy bypass, optional proxy, and mTLS.
pub fn build_mcp_http_client(url: &str, config: &McpServerConfig) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(config.connect_timeout.max(1)))
        .timeout(Duration::from_secs(config.timeout.max(30)));

    if is_loopback_url(url) {
        builder = builder.no_proxy();
    } else if let Some(proxy_url) = &config.proxy
        && !proxy_url.trim().is_empty()
    {
        let proxy = reqwest::Proxy::all(proxy_url.trim())
            .map_err(|e| HermesError::Config(format!("invalid MCP proxy '{proxy_url}': {e}")))?;
        builder = builder.proxy(proxy);
    }

    if let Some(ca_path) = &config.ca_cert
        && !ca_path.trim().is_empty()
    {
        let pem = fs::read(ca_path).map_err(|e| {
            HermesError::Config(format!("failed to read MCP ca_cert '{ca_path}': {e}"))
        })?;
        let cert = reqwest::Certificate::from_pem(&pem).map_err(|e| {
            HermesError::Config(format!("invalid MCP ca_cert PEM '{ca_path}': {e}"))
        })?;
        builder = builder.add_root_certificate(cert);
    }

    if let Some(cert_path) = &config.client_cert
        && !cert_path.trim().is_empty()
    {
        let mut pem = fs::read(cert_path).map_err(|e| {
            HermesError::Config(format!("failed to read MCP client_cert '{cert_path}': {e}"))
        })?;
        if let Some(key_path) = &config.client_key
            && !key_path.trim().is_empty()
        {
            let key_bytes = fs::read(key_path).map_err(|e| {
                HermesError::Config(format!("failed to read MCP client_key '{key_path}': {e}"))
            })?;
            pem.push(b'\n');
            pem.extend_from_slice(&key_bytes);
        }
        let identity = reqwest::Identity::from_pem(&pem).map_err(|e| {
            HermesError::Config(format!("invalid MCP mTLS identity PEM '{cert_path}': {e}"))
        })?;
        builder = builder.identity(identity);
    }

    builder
        .build()
        .map_err(|e| mcp_err("http", format!("failed to build MCP HTTP client: {e}")))
}

/// Streamable HTTP & Legacy SSE transport implementing `McpTransport`.
pub struct HttpTransport {
    server_name: String,
    base_url: String,
    client: reqwest::Client,
    default_headers: HeaderMap,
    mode: RwLock<HttpWireMode>,
    allow_sse_fallback: bool,
    session_id: RwLock<Option<String>>,
    sse_post_url: RwLock<Option<String>>,
    next_id: AtomicU64,
    pending_sse: Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value>>>>>,
    alive: Arc<AtomicBool>,
    notif_tx: broadcast::Sender<McpNotification>,
    sse_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl HttpTransport {
    /// Construct an HTTP transport (either explicit SSE or Streamable HTTP with auto-fallback).
    pub async fn connect(server_name: impl Into<String>, config: &McpServerConfig) -> Result<Self> {
        let server_name = server_name.into();
        let base_url = config
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                HermesError::Config(format!("MCP HTTP server '{server_name}' is missing `url`"))
            })?
            .to_string();

        if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            return Err(HermesError::Config(format!(
                "MCP HTTP server '{server_name}' has invalid URL '{base_url}'"
            )));
        }

        let client = build_mcp_http_client(&base_url, config)?;
        let mut default_headers = HeaderMap::new();
        for (k, v) in &config.headers {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                default_headers.insert(name, val);
            }
        }
        if let Some(token) = &config.bearer_token
            && !token.trim().is_empty()
            && !default_headers.contains_key(AUTHORIZATION)
            && let Ok(val) = HeaderValue::from_str(&format!("Bearer {}", token.trim()))
        {
            default_headers.insert(AUTHORIZATION, val);
        }

        let explicit_sse = config
            .transport
            .as_deref()
            .is_some_and(|t| t.eq_ignore_ascii_case("sse"));
        let explicit_streamable = config.transport.as_deref().is_some_and(|t| {
            t.eq_ignore_ascii_case("streamable_http") || t.eq_ignore_ascii_case("streamable-http")
        });

        let (notif_tx, _) = broadcast::channel(128);
        let transport = Self {
            server_name,
            base_url,
            client,
            default_headers,
            mode: RwLock::new(if explicit_sse {
                HttpWireMode::LegacySse
            } else {
                HttpWireMode::StreamableHttp
            }),
            allow_sse_fallback: !explicit_sse && !explicit_streamable,
            session_id: RwLock::new(None),
            sse_post_url: RwLock::new(None),
            next_id: AtomicU64::new(1),
            pending_sse: Arc::new(Mutex::new(HashMap::new())),
            alive: Arc::new(AtomicBool::new(true)),
            notif_tx,
            sse_task: Mutex::new(None),
        };

        if explicit_sse {
            transport
                .start_legacy_sse(Duration::from_secs(config.connect_timeout.max(5)))
                .await?;
        }

        Ok(transport)
    }

    /// Active wire mode (`StreamableHttp` or `LegacySse`).
    pub fn wire_mode(&self) -> HttpWireMode {
        *self.mode.read()
    }

    /// Current `Mcp-Session-Id` assigned by the server, if any.
    pub fn session_id(&self) -> Option<String> {
        self.session_id.read().clone()
    }

    fn build_request_headers(&self, accept: &str) -> HeaderMap {
        let mut headers = self.default_headers.clone();
        if let Ok(v) = HeaderValue::from_str(accept) {
            headers.insert(ACCEPT, v);
        }
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some(sid) = self.session_id.read().as_deref()
            && let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(MCP_SESSION_ID_HEADER.as_bytes()),
                HeaderValue::from_str(sid),
            )
        {
            headers.insert(name, val);
        }
        headers
    }

    async fn start_legacy_sse(&self, timeout: Duration) -> Result<()> {
        let mut headers = self.default_headers.clone();
        headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));

        let resp = tokio::time::timeout(
            timeout,
            self.client.get(&self.base_url).headers(headers).send(),
        )
        .await
        .map_err(|_| {
            mcp_err(
                &self.server_name,
                format!("MCP SSE server '{}' GET stream timed out", self.server_name),
            )
        })?
        .map_err(|e| {
            mcp_err(
                &self.server_name,
                format!(
                    "MCP SSE server '{}' GET stream failed: {e}",
                    self.server_name
                ),
            )
        })?;

        if !resp.status().is_success() {
            return Err(mcp_err(
                &self.server_name,
                format!(
                    "MCP SSE server '{}' GET stream returned HTTP {}",
                    self.server_name,
                    resp.status().as_u16()
                ),
            ));
        }

        let (ep_tx, ep_rx) = oneshot::channel::<String>();
        let mut ep_tx = Some(ep_tx);
        let base_url = self.base_url.clone();
        let pending = Arc::clone(&self.pending_sse);
        let alive = Arc::clone(&self.alive);
        let notif_tx = self.notif_tx.clone();
        let srv_name = self.server_name.clone();

        let task = tokio::spawn(async move {
            let mut stream = resp.bytes_stream().eventsource();
            while let Some(item) = stream.next().await {
                let Ok(ev) = item else {
                    break;
                };
                if ev.event == "endpoint" {
                    let resolved = resolve_endpoint_url(&base_url, &ev.data);
                    if let Some(tx) = ep_tx.take() {
                        let _ = tx.send(resolved);
                    }
                    continue;
                }
                let trimmed = ev.data.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<JsonRpcMessage>(trimmed) else {
                    continue;
                };
                if let Some(id) = msg.id {
                    let key = id.to_string();
                    if let Some(tx) = pending.lock().remove(&key) {
                        if let Some(err) = msg.error {
                            let _ = tx.send(Err(mcp_err(
                                &srv_name,
                                format!(
                                    "MCP JSON-RPC error {} from '{}': {}",
                                    err.code, srv_name, err.message
                                ),
                            )));
                        } else {
                            let _ = tx.send(Ok(msg.result.unwrap_or(Value::Null)));
                        }
                    }
                } else if let Some(method) = msg.method {
                    let _ = notif_tx.send(McpNotification {
                        method,
                        params: msg.params,
                    });
                }
            }
            alive.store(false, Ordering::SeqCst);
            let mut guard = pending.lock();
            for (_, tx) in guard.drain() {
                let _ = tx.send(Err(mcp_err(
                    &srv_name,
                    format!("MCP SSE stream for '{srv_name}' closed before responding"),
                )));
            }
        });

        *self.sse_task.lock() = Some(task);

        let endpoint_url = tokio::time::timeout(timeout, ep_rx)
            .await
            .map_err(|_| {
                mcp_err(
                    &self.server_name,
                    format!(
                        "MCP SSE server '{}' did not emit `endpoint` event within {}s",
                        self.server_name,
                        timeout.as_secs()
                    ),
                )
            })?
            .map_err(|_| {
                mcp_err(
                    &self.server_name,
                    format!(
                        "MCP SSE server '{}' stream closed before emitting `endpoint` event",
                        self.server_name
                    ),
                )
            })?;

        *self.sse_post_url.write() = Some(endpoint_url);
        *self.mode.write() = HttpWireMode::LegacySse;
        self.alive.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn send_streamable_request(
        &self,
        req: &JsonRpcRequest,
        timeout: Duration,
    ) -> std::result::Result<Value, (Option<u16>, HermesError)> {
        let headers = self.build_request_headers("application/json, text/event-stream");
        let resp = tokio::time::timeout(
            timeout,
            self.client
                .post(&self.base_url)
                .headers(headers)
                .json(req)
                .send(),
        )
        .await
        .map_err(|_| {
            (
                None,
                mcp_err(
                    &self.server_name,
                    format!(
                        "MCP HTTP server '{}' timed out on '{}'",
                        self.server_name, req.method
                    ),
                ),
            )
        })?
        .map_err(|e| {
            (
                None,
                mcp_err(
                    &self.server_name,
                    format!("MCP HTTP server '{}' POST failed: {e}", self.server_name),
                ),
            )
        })?;

        if let Some(sid) = resp
            .headers()
            .get(MCP_SESSION_ID_HEADER)
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.is_empty())
        {
            *self.session_id.write() = Some(sid.to_string());
        }

        let status = resp.status().as_u16();
        if !resp.status().is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err((
                Some(status),
                mcp_err(
                    &self.server_name,
                    format!(
                        "MCP HTTP server '{}' returned HTTP {status}: {}",
                        self.server_name,
                        body.chars().take(300).collect::<String>()
                    ),
                ),
            ));
        }

        let content_type = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();

        if content_type == "text/event-stream" {
            let target_id = req.id.to_string();
            let mut stream = resp.bytes_stream().eventsource();
            while let Some(item) = stream.next().await {
                let ev = item.map_err(|e| {
                    (
                        None,
                        mcp_err(
                            &self.server_name,
                            format!(
                                "MCP Streamable HTTP SSE decode error from '{}': {e}",
                                self.server_name
                            ),
                        ),
                    )
                })?;
                let trimmed = ev.data.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<JsonRpcMessage>(trimmed) else {
                    continue;
                };
                if let Some(id) = msg.id {
                    if id.to_string() == target_id {
                        if let Some(err) = msg.error {
                            return Err((
                                None,
                                mcp_err(
                                    &self.server_name,
                                    format!(
                                        "MCP JSON-RPC error {} from '{}': {}",
                                        err.code, self.server_name, err.message
                                    ),
                                ),
                            ));
                        }
                        return Ok(msg.result.unwrap_or(Value::Null));
                    }
                } else if let Some(method) = msg.method {
                    let _ = self.notif_tx.send(McpNotification {
                        method,
                        params: msg.params,
                    });
                }
            }
            return Err((
                None,
                mcp_err(
                    &self.server_name,
                    format!(
                        "MCP Streamable HTTP SSE stream from '{}' ended without response for '{}'",
                        self.server_name, req.method
                    ),
                ),
            ));
        }

        let msg: JsonRpcMessage = resp.json().await.map_err(|e| {
            (
                None,
                mcp_err(
                    &self.server_name,
                    format!(
                        "MCP HTTP server '{}' returned invalid JSON-RPC payload: {e}",
                        self.server_name
                    ),
                ),
            )
        })?;
        if let Some(err) = msg.error {
            return Err((
                None,
                mcp_err(
                    &self.server_name,
                    format!(
                        "MCP JSON-RPC error {} from '{}': {}",
                        err.code, self.server_name, err.message
                    ),
                ),
            ));
        }
        Ok(msg.result.unwrap_or(Value::Null))
    }

    async fn send_legacy_sse_request(
        &self,
        req: &JsonRpcRequest,
        timeout: Duration,
    ) -> Result<Value> {
        let post_url = self.sse_post_url.read().clone().ok_or_else(|| {
            mcp_err(
                &self.server_name,
                format!("MCP SSE server '{}' has no endpoint URL", self.server_name),
            )
        })?;
        let key = req.id.to_string();
        let (tx, rx) = oneshot::channel();
        self.pending_sse.lock().insert(key.clone(), tx);

        let headers = self.build_request_headers("application/json");
        let resp = tokio::time::timeout(
            timeout,
            self.client
                .post(&post_url)
                .headers(headers)
                .json(req)
                .send(),
        )
        .await
        .map_err(|_| {
            self.pending_sse.lock().remove(&key);
            mcp_err(
                &self.server_name,
                format!(
                    "MCP SSE server '{}' POST timed out on '{}'",
                    self.server_name, req.method
                ),
            )
        })?
        .map_err(|e| {
            self.pending_sse.lock().remove(&key);
            mcp_err(
                &self.server_name,
                format!("MCP SSE server '{}' POST failed: {e}", self.server_name),
            )
        })?;

        if !resp.status().is_success() {
            self.pending_sse.lock().remove(&key);
            return Err(mcp_err(
                &self.server_name,
                format!(
                    "MCP SSE server '{}' POST returned HTTP {}",
                    self.server_name,
                    resp.status().as_u16()
                ),
            ));
        }

        // Some SSE servers reply directly with 200 JSON instead of 202 + SSE event.
        if resp.status().as_u16() == 200 {
            let body = resp.text().await.unwrap_or_default();
            if let Ok(msg) = serde_json::from_str::<JsonRpcMessage>(body.trim())
                && msg.id.as_ref().is_some_and(|id| id.to_string() == key)
            {
                self.pending_sse.lock().remove(&key);
                if let Some(err) = msg.error {
                    return Err(mcp_err(
                        &self.server_name,
                        format!(
                            "MCP JSON-RPC error {} from '{}': {}",
                            err.code, self.server_name, err.message
                        ),
                    ));
                }
                return Ok(msg.result.unwrap_or(Value::Null));
            }
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(mcp_err(
                &self.server_name,
                format!(
                    "MCP SSE server '{}' stream closed while waiting for '{}'",
                    self.server_name, req.method
                ),
            )),
            Err(_) => {
                self.pending_sse.lock().remove(&key);
                Err(mcp_err(
                    &self.server_name,
                    format!(
                        "MCP SSE server '{}' timed out waiting on SSE response for '{}'",
                        self.server_name, req.method
                    ),
                ))
            }
        }
    }
}

impl Drop for HttpTransport {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
        if let Some(handle) = self.sse_task.lock().take() {
            handle.abort();
        }
    }
}

#[async_trait]
impl McpTransport for HttpTransport {
    async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = JsonRpcRequest::new(id, method, params);
        match self.wire_mode() {
            HttpWireMode::StreamableHttp => {
                match self.send_streamable_request(&req, timeout).await {
                    Ok(v) => Ok(v),
                    Err((Some(status), _err))
                        if self.allow_sse_fallback
                            && method == "initialize"
                            && STREAMABLE_REJECT_STATUSES.contains(&status) =>
                    {
                        self.start_legacy_sse(timeout).await?;
                        let fallback_id = self.next_id.fetch_add(1, Ordering::Relaxed);
                        let fallback_req = JsonRpcRequest {
                            id: JsonRpcId::Number(fallback_id),
                            ..req
                        };
                        self.send_legacy_sse_request(&fallback_req, timeout).await
                    }
                    Err((_, err)) => Err(err),
                }
            }
            HttpWireMode::LegacySse => self.send_legacy_sse_request(&req, timeout).await,
        }
    }

    async fn notify(&self, method: &str, params: Option<Value>) -> Result<()> {
        let notif = JsonRpcNotification::new(method, params);
        let url = match self.wire_mode() {
            HttpWireMode::StreamableHttp => self.base_url.clone(),
            HttpWireMode::LegacySse => self
                .sse_post_url
                .read()
                .clone()
                .unwrap_or_else(|| self.base_url.clone()),
        };
        let headers = self.build_request_headers("application/json, text/event-stream");
        let resp = self
            .client
            .post(&url)
            .headers(headers)
            .json(&notif)
            .send()
            .await
            .map_err(|e| {
                mcp_err(
                    &self.server_name,
                    format!(
                        "MCP HTTP server '{}' notify '{method}' failed: {e}",
                        self.server_name
                    ),
                )
            })?;
        if !resp.status().is_success() && resp.status().as_u16() != 202 {
            return Err(mcp_err(
                &self.server_name,
                format!(
                    "MCP HTTP server '{}' notify '{method}' returned HTTP {}",
                    self.server_name,
                    resp.status().as_u16()
                ),
            ));
        }
        Ok(())
    }

    async fn close(&self) -> Result<()> {
        self.alive.store(false, Ordering::SeqCst);
        if let Some(handle) = self.sse_task.lock().take() {
            handle.abort();
        }
        if self.wire_mode() == HttpWireMode::StreamableHttp && self.session_id.read().is_some() {
            let headers = self.build_request_headers("application/json");
            let _ = self
                .client
                .delete(&self.base_url)
                .headers(headers)
                .send()
                .await;
        }
        *self.session_id.write() = None;
        Ok(())
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    fn notifications(&self) -> broadcast::Receiver<McpNotification> {
        self.notif_tx.subscribe()
    }

    fn metadata(&self) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        map.insert(
            "transport".to_string(),
            match self.wire_mode() {
                HttpWireMode::StreamableHttp => "streamable_http".to_string(),
                HttpWireMode::LegacySse => "sse".to_string(),
            },
        );
        if let Some(sid) = self.session_id() {
            map.insert("session_id".to_string(), sid);
        }
        map
    }
}
