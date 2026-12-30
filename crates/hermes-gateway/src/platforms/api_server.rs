//! OpenAI-compatible HTTP API server (`:8642`) mirrored 1:1 from
//! `./reference/hermes-agent/gateway/platforms/api_server.py`.
//!
//! Endpoints:
//! - `GET /health`, `GET /health/detailed`
//! - `GET /v1/models`, `GET /v1/capabilities`
//! - `POST /v1/chat/completions` (non-streaming JSON & streaming SSE) — executes real `AIAgent`
//! - `POST /v1/responses` — executes real `AIAgent`
//! - `POST /v1/runs`, `GET /v1/runs/{run_id}`, `GET /v1/runs/{run_id}/events` (SSE),
//!   `POST /v1/runs/{run_id}/steer`, `POST /v1/runs/{run_id}/stop`
//! - `GET /api/sessions`, `POST /api/sessions`, `GET /api/sessions/{id}`, `DELETE /api/sessions/{id}`
//! - Supports `Authorization: Bearer <api_key>`, `X-Hermes-Session-Id`, `X-Hermes-Session-Key`,
//!   and `/p/<profile>/...` profile multiplexing.

use std::collections::{BTreeMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;

use base64::Engine as _;
use hermes_core::agent::{AIAgent, TurnEvent};
use hermes_core::interrupt::InterruptController;
use hermes_dashboard::{DashboardState, handle_dashboard_http_with_query};
use hermes_types::wire::{ContentPart, ImageUrl, MessageContent};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::daemon::GatewayRunner;
use crate::platforms::{
    HttpRequest, constant_time_eq, read_http_request, write_http_response, write_sse_response,
};
use crate::session::Platform;
use crate::{GatewayAgentFactory, ProfileAgentFactory};

pub const DEFAULT_API_SERVER_PORT: u16 = 8642;
pub const MAX_API_BODY_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_WEB_ATTACHMENT_BYTES: usize = 15 * 1024 * 1024;

struct ApiSession {
    session_id: String,
    session_key: Option<String>,
    model: String,
    agent: Arc<AsyncMutex<AIAgent>>,
    interrupts: Arc<InterruptController>,
    created_at: String,
}

#[derive(Debug, Clone)]
struct RunRecord {
    run_id: String,
    session_id: String,
    status: String,
    output_text: String,
    api_calls: usize,
    tool_iterations: usize,
    events: Vec<Value>,
}

pub struct ApiServerConfig {
    pub api_key: Option<String>,
    pub default_model: String,
    pub served_profiles: HashSet<String>,
    pub dashboard: Option<Arc<DashboardState>>,
    pub gateway: Option<Arc<GatewayRunner>>,
    pub profile_factory: Option<ProfileAgentFactory>,
}

impl Default for ApiServerConfig {
    fn default() -> Self {
        let mut profiles = HashSet::new();
        profiles.insert("default".to_string());
        Self {
            api_key: None,
            default_model: "hermes-agent".to_string(),
            served_profiles: profiles,
            dashboard: None,
            gateway: None,
            profile_factory: None,
        }
    }
}

pub struct ApiServerState {
    config: ApiServerConfig,
    factory: GatewayAgentFactory,
    sessions: Mutex<BTreeMap<String, ApiSession>>,
    runs: Mutex<BTreeMap<String, RunRecord>>,
}

type SessionHandles = (Arc<AsyncMutex<AIAgent>>, Arc<InterruptController>, String);

impl ApiServerState {
    pub fn new(config: ApiServerConfig, factory: GatewayAgentFactory) -> Self {
        Self {
            config,
            factory,
            sessions: Mutex::new(BTreeMap::new()),
            runs: Mutex::new(BTreeMap::new()),
        }
    }

    fn get_or_create_session(
        &self,
        session_id: &str,
        session_key: Option<&str>,
        model: Option<&str>,
    ) -> Result<SessionHandles, String> {
        self.get_or_create_profile_session("default", session_id, session_key, model)
    }

    fn get_or_create_profile_session(
        &self,
        profile: &str,
        session_id: &str,
        session_key: Option<&str>,
        model: Option<&str>,
    ) -> Result<SessionHandles, String> {
        let cache_key = if profile.is_empty() || profile == "default" {
            session_id.to_string()
        } else {
            format!("{profile}::{session_id}")
        };
        if let Some(existing) = self.sessions.lock().get(&cache_key) {
            return Ok((
                Arc::clone(&existing.agent),
                Arc::clone(&existing.interrupts),
                existing.model.clone(),
            ));
        }
        let agent = if let Some(ref pf) = self.config.profile_factory {
            pf(profile, session_id, model)?
        } else {
            (self.factory)(session_id, model)?
        };
        let actual_model = agent.config.model.clone();
        let interrupts = Arc::clone(&agent.interrupts);
        let agent_arc = Arc::new(AsyncMutex::new(agent));
        self.sessions.lock().insert(
            cache_key,
            ApiSession {
                session_id: session_id.to_string(),
                session_key: session_key.map(str::to_string),
                model: actual_model.clone(),
                agent: Arc::clone(&agent_arc),
                interrupts: Arc::clone(&interrupts),
                created_at: chrono::Utc::now().to_rfc3339(),
            },
        );
        Ok((agent_arc, interrupts, actual_model))
    }

    fn extract_prompt(body: &Value) -> String {
        if let Some(messages) = body.get("messages").and_then(Value::as_array) {
            for m in messages.iter().rev() {
                if m.get("role").and_then(Value::as_str) == Some("user") {
                    if let Some(s) = m.get("content").and_then(Value::as_str) {
                        return s.to_string();
                    }
                    if let Some(parts) = m.get("content").and_then(Value::as_array) {
                        let joined: Vec<&str> = parts
                            .iter()
                            .filter_map(|p| p.get("text").and_then(Value::as_str))
                            .collect();
                        if !joined.is_empty() {
                            return joined.join("\n");
                        }
                    }
                }
            }
        }
        if let Some(input) = body.get("input").and_then(Value::as_str) {
            return input.to_string();
        }
        if let Some(prompt) = body.get("prompt").and_then(Value::as_str) {
            return prompt.to_string();
        }
        String::new()
    }
}

/// Running OpenAI-compatible `APIServerAdapter` handle.
pub struct ApiServerHandle {
    pub addr: SocketAddr,
    pub state: Arc<ApiServerState>,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl ApiServerHandle {
    pub async fn start(
        bind_addr: &str,
        config: ApiServerConfig,
        factory: GatewayAgentFactory,
    ) -> Result<Self, String> {
        let listener = TcpListener::bind(bind_addr)
            .await
            .map_err(|e| format!("failed to bind api_server on '{bind_addr}': {e}"))?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let state = Arc::new(ApiServerState::new(config, factory));
        let cancel = CancellationToken::new();
        let cancel_loop = cancel.clone();
        let state_loop = Arc::clone(&state);

        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = cancel_loop.cancelled() => break,
                    res = listener.accept() => {
                        let Ok((mut stream, _)) = res else { break; };
                        let st = Arc::clone(&state_loop);
                        tokio::spawn(async move {
                            let req = match read_http_request(&mut stream, MAX_API_BODY_BYTES).await {
                                Ok(r) => r,
                                Err(e) if e == "payload_too_large" => {
                                    let _ = write_http_response(&mut stream, 413, "application/json", &[], b"{\"error\":\"payload too large\"}").await;
                                    return;
                                }
                                Err(_) => return,
                            };
                            handle_api_request(&mut stream, &st, &req).await;
                        });
                    }
                }
            }
        });

        Ok(Self {
            addr,
            state,
            cancel,
            task,
        })
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn shutdown(self) {
        self.cancel.cancel();
        self.task.abort();
    }
}

async fn handle_api_request(
    stream: &mut tokio::net::TcpStream,
    state: &ApiServerState,
    req: &HttpRequest,
) {
    // Resolve optional `/p/<profile>/...` prefix (fail closed with 404 for unserved profiles).
    let path = if let Some(rest) = req.path.strip_prefix("/p/") {
        if let Some((profile, tail)) = rest.split_once('/') {
            if !state.config.served_profiles.contains(profile) {
                let body =
                    json!({ "error": format!("profile '{profile}' not served") }).to_string();
                let _ = write_http_response(stream, 404, "application/json", &[], body.as_bytes())
                    .await;
                return;
            }
            format!("/{tail}")
        } else {
            req.path.clone()
        }
    } else {
        req.path.clone()
    };

    // Unauthenticated health endpoints & embedded dashboard HTML shell.
    if req.method == "GET" && (path == "/health" || path == "/health/detailed") {
        let payload = json!({
            "status": "ok",
            "version": env!("CARGO_PKG_VERSION"),
            "sessions": state.sessions.lock().len(),
            "runs": state.runs.lock().len(),
        })
        .to_string();
        let _ = write_http_response(stream, 200, "application/json", &[], payload.as_bytes()).await;
        return;
    }
    if req.method == "GET"
        && (path == "/dashboard" || path == "/dashboard/")
        && let Some(ref dash) = state.config.dashboard
        && let Some(resp) =
            handle_dashboard_http_with_query(dash, &req.method, &path, &req.query, &req.body).await
    {
        let _ = write_http_response(stream, resp.status, resp.content_type, &[], &resp.body).await;
        return;
    }

    // Unified Platform HTTP Webhook routes (`/webhooks/<platform>`).
    if let Some(plat_slug) = path.strip_prefix("/webhooks/")
        && let Some(ref gw) = state.config.gateway
    {
        let platform_opt = match plat_slug
            .trim_end_matches('/')
            .to_ascii_lowercase()
            .as_str()
        {
            "whatsapp-cloud" | "whatsapp_cloud" => Some(Platform::WhatsappCloud),
            "sms" | "twilio" => Some(Platform::Sms),
            "bluebubbles" => Some(Platform::Bluebubbles),
            "teams" => Some(Platform::Teams),
            "google-chat" | "google_chat" => Some(Platform::GoogleChat),
            "line" => Some(Platform::Line),
            "a2a" => Some(Platform::A2a),
            "buzz" => Some(Platform::Buzz),
            "photon" => Some(Platform::Photon),
            "raft" => Some(Platform::Raft),
            _ => None,
        };
        if let Some(platform) = platform_opt {
            let query_str: String = req
                .query
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("&");
            let headers_map: std::collections::HashMap<String, String> = req
                .headers
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            match gw.handle_platform_webhook(
                platform,
                &req.method,
                &query_str,
                &headers_map,
                &req.body,
            ) {
                Ok(res) => {
                    let _ = write_http_response(
                        stream,
                        res.http_status,
                        &res.content_type,
                        &[],
                        res.response_body.as_bytes(),
                    )
                    .await;
                }
                Err(e) => {
                    hermes_types::redaction::log_stderr(
                        "WARN",
                        "webhook",
                        &format!("webhook /webhooks/{plat_slug} rejected: {e}"),
                    );
                    let body = json!({ "error": e }).to_string();
                    let _ =
                        write_http_response(stream, 403, "application/json", &[], body.as_bytes())
                            .await;
                }
            }
            return;
        }
    }

    // Bearer authentication check when `api_key` is configured.
    // Also accepts `?token=<api_key>` on `/api/dashboard/*` for EventSource and dashboard clients.
    if let Some(expected_key) = state.config.api_key.as_deref()
        && !expected_key.is_empty()
    {
        let header_tok = req
            .header("authorization")
            .and_then(|h| h.strip_prefix("Bearer "))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let query_tok = if path.starts_with("/api/dashboard/") {
            req.query
                .get("token")
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        let provided = header_tok.or(query_tok).unwrap_or("");
        if !constant_time_eq(provided.as_bytes(), expected_key.as_bytes()) {
            let _ = write_http_response(
                stream,
                401,
                "application/json",
                &[],
                br#"{"error":{"message":"Unauthorized","type":"auth_error"}}"#,
            )
            .await;
            return;
        }
    }

    // Authenticated Dashboard SSE & REST Control APIs (`/api/dashboard/*`).
    if path.starts_with("/api/dashboard/") {
        let Some(ref dash) = state.config.dashboard else {
            let _ = write_http_response(
                stream,
                404,
                "application/json",
                &[],
                br#"{"error":"dashboard not mounted"}"#,
            )
            .await;
            return;
        };
        if req.method == "GET" && path == "/api/dashboard/events" {
            let recent = dash.telemetry.recent_events();
            let mut sse = String::new();
            for ev in recent {
                if let Ok(line) = serde_json::to_string(&ev) {
                    sse.push_str(&format!("data: {line}\n\n"));
                }
            }
            if req
                .query
                .get("once")
                .is_some_and(|v| v == "1" || v == "true")
            {
                sse.push_str("data: [DONE]\n\n");
                let _ = write_sse_response(stream, &[], &sse).await;
                return;
            }
            // Stream initial snapshot + live events with keep-alive heartbeats until disconnect.
            let mut rx = dash.telemetry.subscribe();
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nX-Accel-Buffering: no\r\nConnection: close\r\n\r\n: connected\n\n";
            use tokio::io::AsyncWriteExt;
            if stream.write_all(head.as_bytes()).await.is_err() {
                return;
            }
            if !sse.is_empty() && stream.write_all(sse.as_bytes()).await.is_err() {
                return;
            }
            let _ = stream.flush().await;
            loop {
                match tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv()).await {
                    Ok(Ok(ev)) => {
                        if let Ok(line) = serde_json::to_string(&ev) {
                            let frame = format!("data: {line}\n\n");
                            if stream.write_all(frame.as_bytes()).await.is_err() {
                                break;
                            }
                            let _ = stream.flush().await;
                        }
                    }
                    Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                    Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => break,
                    Err(_) => {
                        if stream.write_all(b": keepalive\n\n").await.is_err() {
                            break;
                        }
                        let _ = stream.flush().await;
                    }
                }
            }
            return;
        }
        // Live Web Chat SSE streaming (`POST /api/dashboard/chat`) & cancel (`POST /api/dashboard/chat/stop`).
        if req.method == "POST" && path == "/api/dashboard/chat/stop" {
            let val = serde_json::from_slice::<Value>(&req.body).unwrap_or_else(|_| json!({}));
            let sid = val.get("session_id").and_then(Value::as_str).unwrap_or("");
            let prof = val
                .get("profile")
                .and_then(Value::as_str)
                .or_else(|| req.query.get("profile").map(String::as_str))
                .unwrap_or("default");
            let cache_key = if prof.is_empty() || prof == "default" {
                sid.to_string()
            } else {
                format!("{prof}::{sid}")
            };
            let intr_opt = {
                let sessions = state.sessions.lock();
                sessions
                    .get(&cache_key)
                    .or_else(|| sessions.get(sid))
                    .map(|s| Arc::clone(&s.interrupts))
            };
            if let Some(intr) = intr_opt {
                intr.interrupt(Some("dashboard:stop"), false).await;
                let resp =
                    json!({ "stopped": true, "session_id": sid, "profile": prof }).to_string();
                let _ = write_http_response(stream, 200, "application/json", &[], resp.as_bytes())
                    .await;
            } else {
                let resp =
                    json!({ "stopped": false, "session_id": sid, "error": "session not active" })
                        .to_string();
                let _ = write_http_response(stream, 200, "application/json", &[], resp.as_bytes())
                    .await;
            }
            return;
        }
        if req.method == "POST" && path == "/api/dashboard/chat" {
            handle_dashboard_chat_sse(stream, state, dash, req).await;
            return;
        }
        if req.method == "GET" && path == "/api/dashboard/system" {
            let prof_param = req.query.get("profile").map(String::as_str);
            let (prof_name, prof_dir) = dash
                .resolve_profile_dir(prof_param)
                .unwrap_or_else(|_| ("default".to_string(), dash.home_dir.clone()));
            let paths = hermes_types::paths::HermesPaths::from_home(&prof_dir);
            let cfg = hermes_types::config::HermesConfig::load(&paths).unwrap_or_default();
            let active_adapters: Vec<Value> = state
                .config
                .gateway
                .as_ref()
                .map(|gw| {
                    gw.active_adapters()
                        .into_iter()
                        .map(|(prof, adp)| {
                            json!({
                                "platform": adp.platform().as_str(),
                                "profile": prof,
                                "status": "online",
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let cron_jobs_count = if let Some(ref cs) = dash.cron_store {
                cs.list_jobs().await.map(|v| v.len()).unwrap_or(0)
            } else {
                0
            };
            let payload = json!({
                "version": env!("CARGO_PKG_VERSION"),
                "profile": prof_name,
                "uptime_secs": dash.started_at.elapsed().as_secs(),
                "active_adapters": active_adapters,
                "mcp_configured_count": cfg.mcp_servers.len(),
                "profiles_count": dash.list_profiles().len(),
                "cron_jobs_count": cron_jobs_count,
                "memory_rss_mb": hermes_dashboard::pro::read_process_rss_mb(),
                "router_enabled": cfg.extensions.router.enabled,
            })
            .to_string();
            let _ =
                write_http_response(stream, 200, "application/json", &[], payload.as_bytes()).await;
            return;
        }
        if let Some(resp) =
            handle_dashboard_http_with_query(dash, &req.method, &path, &req.query, &req.body).await
        {
            // Hot-reload live gateway & web-chat sessions when MEMORY.md/USER.md/SOUL.md, SKILL.md,
            // router, MCP servers, or settings/.env change.
            if (req.method == "PUT" || req.method == "DELETE")
                && resp.status == 200
                && (path == "/api/dashboard/memory"
                    || path == "/api/dashboard/skills"
                    || path == "/api/dashboard/router"
                    || path == "/api/dashboard/mcp"
                    || path == "/api/dashboard/settings")
            {
                state.sessions.lock().clear();
                if let Some(ref gw) = state.config.gateway {
                    gw.inbound.invalidate_sessions().await;
                }
            }
            if req.method == "DELETE"
                && resp.status == 200
                && let Some(sid) = path.strip_prefix("/api/dashboard/sessions/")
            {
                let prof = req
                    .query
                    .get("profile")
                    .map(String::as_str)
                    .unwrap_or("default");
                let cache_key = if prof.is_empty() || prof == "default" {
                    sid.to_string()
                } else {
                    format!("{prof}::{sid}")
                };
                state.sessions.lock().remove(&cache_key);
                state.sessions.lock().remove(sid);
            }
            let extra_hdr_refs: Vec<(&str, &str)> = resp
                .extra_headers
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let _ = write_http_response(
                stream,
                resp.status,
                resp.content_type,
                &extra_hdr_refs,
                &resp.body,
            )
            .await;
            return;
        }
    }

    match (req.method.as_str(), path.as_str()) {
        ("GET", "/v1/models") => {
            let payload = json!({
                "object": "list",
                "data": [{
                    "id": state.config.default_model,
                    "object": "model",
                    "owned_by": "hermes-agent",
                }]
            })
            .to_string();
            let _ =
                write_http_response(stream, 200, "application/json", &[], payload.as_bytes()).await;
        }
        ("GET", "/v1/capabilities") => {
            let payload = json!({
                "features": {
                    "run_status": true,
                    "run_events_sse": true,
                    "run_stop": true,
                    "run_steer": true,
                    "session_continuity_header": "X-Hermes-Session-Id",
                    "session_key_header": "X-Hermes-Session-Key",
                }
            })
            .to_string();
            let _ =
                write_http_response(stream, 200, "application/json", &[], payload.as_bytes()).await;
        }
        ("POST", "/v1/chat/completions") => {
            let Ok(body) = serde_json::from_slice::<Value>(&req.body) else {
                let _ = write_http_response(
                    stream,
                    400,
                    "application/json",
                    &[],
                    br#"{"error":"invalid JSON"}"#,
                )
                .await;
                return;
            };
            let sid = req
                .header("x-hermes-session-id")
                .map(str::to_string)
                .unwrap_or_else(|| format!("api_{}", &Uuid::new_v4().simple().to_string()[..12]));
            let skey = req.header("x-hermes-session-key");
            let model = body.get("model").and_then(Value::as_str);
            let is_stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
            let prompt = ApiServerState::extract_prompt(&body);

            let (agent_arc, _, actual_model) = match state.get_or_create_session(&sid, skey, model)
            {
                Ok(v) => v,
                Err(e) => {
                    let msg = json!({ "error": e }).to_string();
                    let _ =
                        write_http_response(stream, 500, "application/json", &[], msg.as_bytes())
                            .await;
                    return;
                }
            };

            let outcome = {
                let mut agent = agent_arc.lock().await;
                agent.run_conversation(&prompt).await
            };
            match outcome {
                Ok(out) => {
                    let cmpl_id =
                        format!("chatcmpl-{}", &Uuid::new_v4().simple().to_string()[..12]);
                    let created = chrono::Utc::now().timestamp();
                    let session_hdrs = [
                        ("X-Hermes-Session-Id", sid.as_str()),
                        ("X-Hermes-Session-Key", skey.unwrap_or(sid.as_str())),
                    ];
                    if is_stream {
                        let chunk1 = json!({
                            "id": cmpl_id,
                            "object": "chat.completion.chunk",
                            "created": created,
                            "model": actual_model,
                            "choices": [{
                                "index": 0,
                                "delta": { "role": "assistant", "content": out.final_text },
                                "finish_reason": Value::Null,
                            }]
                        });
                        let chunk2 = json!({
                            "id": cmpl_id,
                            "object": "chat.completion.chunk",
                            "created": created,
                            "model": actual_model,
                            "choices": [{
                                "index": 0,
                                "delta": {},
                                "finish_reason": "stop",
                            }]
                        });
                        let sse = format!("data: {chunk1}\n\ndata: {chunk2}\n\ndata: [DONE]\n\n");
                        let _ = write_sse_response(stream, &session_hdrs, &sse).await;
                    } else {
                        let resp = json!({
                            "id": cmpl_id,
                            "object": "chat.completion",
                            "created": created,
                            "model": actual_model,
                            "choices": [{
                                "index": 0,
                                "message": {
                                    "role": "assistant",
                                    "content": out.final_text,
                                },
                                "finish_reason": "stop",
                            }],
                            "usage": {
                                "prompt_tokens": out.usage.input_tokens,
                                "completion_tokens": out.usage.output_tokens,
                                "total_tokens": out.usage.input_tokens + out.usage.output_tokens,
                            }
                        })
                        .to_string();
                        let _ = write_http_response(
                            stream,
                            200,
                            "application/json",
                            &session_hdrs,
                            resp.as_bytes(),
                        )
                        .await;
                    }
                }
                Err(e) => {
                    let msg = json!({ "error": e.to_string() }).to_string();
                    let _ =
                        write_http_response(stream, 500, "application/json", &[], msg.as_bytes())
                            .await;
                }
            }
        }
        ("POST", "/v1/responses") => {
            let Ok(body) = serde_json::from_slice::<Value>(&req.body) else {
                let _ = write_http_response(
                    stream,
                    400,
                    "application/json",
                    &[],
                    br#"{"error":"invalid JSON"}"#,
                )
                .await;
                return;
            };
            let sid = req
                .header("x-hermes-session-id")
                .map(str::to_string)
                .unwrap_or_else(|| format!("resp_{}", &Uuid::new_v4().simple().to_string()[..12]));
            let model = body.get("model").and_then(Value::as_str);
            let prompt = ApiServerState::extract_prompt(&body);
            let Ok((agent_arc, _, actual_model)) = state.get_or_create_session(&sid, None, model)
            else {
                let _ = write_http_response(
                    stream,
                    500,
                    "application/json",
                    &[],
                    br#"{"error":"session init failed"}"#,
                )
                .await;
                return;
            };
            let outcome = {
                let mut agent = agent_arc.lock().await;
                agent.run_conversation(&prompt).await
            };
            match outcome {
                Ok(out) => {
                    let resp_id = format!("resp_{}", &Uuid::new_v4().simple().to_string()[..12]);
                    let resp = json!({
                        "id": resp_id,
                        "object": "response",
                        "status": "completed",
                        "model": actual_model,
                        "output_text": out.final_text,
                        "output": [{
                            "type": "message",
                            "role": "assistant",
                            "content": [{ "type": "output_text", "text": out.final_text }]
                        }]
                    })
                    .to_string();
                    let hdrs = [("X-Hermes-Session-Id", sid.as_str())];
                    let _ = write_http_response(
                        stream,
                        200,
                        "application/json",
                        &hdrs,
                        resp.as_bytes(),
                    )
                    .await;
                }
                Err(e) => {
                    let msg = json!({ "error": e.to_string() }).to_string();
                    let _ =
                        write_http_response(stream, 500, "application/json", &[], msg.as_bytes())
                            .await;
                }
            }
        }
        ("POST", "/v1/runs") => {
            let Ok(body) = serde_json::from_slice::<Value>(&req.body) else {
                let _ = write_http_response(
                    stream,
                    400,
                    "application/json",
                    &[],
                    br#"{"error":"invalid JSON"}"#,
                )
                .await;
                return;
            };
            let run_id = format!("run_{}", &Uuid::new_v4().simple().to_string()[..12]);
            let sid = body
                .get("session_id")
                .and_then(Value::as_str)
                .or_else(|| req.header("x-hermes-session-id"))
                .map(str::to_string)
                .unwrap_or_else(|| format!("sess_{}", &Uuid::new_v4().simple().to_string()[..10]));
            let model = body.get("model").and_then(Value::as_str);
            let prompt = ApiServerState::extract_prompt(&body);

            let Ok((agent_arc, _, _)) = state.get_or_create_session(&sid, None, model) else {
                let _ = write_http_response(
                    stream,
                    500,
                    "application/json",
                    &[],
                    br#"{"error":"session init failed"}"#,
                )
                .await;
                return;
            };
            let outcome = {
                let mut agent = agent_arc.lock().await;
                agent.run_conversation(&prompt).await
            };
            match outcome {
                Ok(out) => {
                    let events = vec![
                        json!({ "type": "run.started", "run_id": run_id, "session_id": sid }),
                        json!({ "type": "run.delta", "run_id": run_id, "delta": out.final_text }),
                        json!({ "type": "run.completed", "run_id": run_id, "output_text": out.final_text }),
                    ];
                    let rec = RunRecord {
                        run_id: run_id.clone(),
                        session_id: sid.clone(),
                        status: "completed".to_string(),
                        output_text: out.final_text.clone(),
                        api_calls: out.api_calls,
                        tool_iterations: out.tool_iterations,
                        events,
                    };
                    state.runs.lock().insert(run_id.clone(), rec);
                    let resp = json!({
                        "run_id": run_id,
                        "session_id": sid,
                        "status": "completed",
                        "output_text": out.final_text,
                        "api_calls": out.api_calls,
                    })
                    .to_string();
                    let _ =
                        write_http_response(stream, 200, "application/json", &[], resp.as_bytes())
                            .await;
                }
                Err(e) => {
                    let msg = json!({ "error": e.to_string() }).to_string();
                    let _ =
                        write_http_response(stream, 500, "application/json", &[], msg.as_bytes())
                            .await;
                }
            }
        }
        ("GET", "/api/sessions") => {
            let list: Vec<Value> = state
                .sessions
                .lock()
                .values()
                .map(|s| {
                    json!({
                        "session_id": s.session_id,
                        "session_key": s.session_key,
                        "model": s.model,
                        "created_at": s.created_at,
                    })
                })
                .collect();
            let resp = json!({ "sessions": list }).to_string();
            let _ =
                write_http_response(stream, 200, "application/json", &[], resp.as_bytes()).await;
        }
        ("POST", "/api/sessions") => {
            let body = serde_json::from_slice::<Value>(&req.body).unwrap_or_else(|_| json!({}));
            let sid = body
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("sess_{}", &Uuid::new_v4().simple().to_string()[..10]));
            let model = body.get("model").and_then(Value::as_str);
            match state.get_or_create_session(&sid, None, model) {
                Ok((_, _, actual_model)) => {
                    let resp = json!({ "session_id": sid, "model": actual_model }).to_string();
                    let _ =
                        write_http_response(stream, 201, "application/json", &[], resp.as_bytes())
                            .await;
                }
                Err(e) => {
                    let msg = json!({ "error": e }).to_string();
                    let _ =
                        write_http_response(stream, 500, "application/json", &[], msg.as_bytes())
                            .await;
                }
            }
        }
        _ => {
            // Dynamic routes: `/v1/runs/{run_id}...` and `/api/sessions/{session_id}`
            if let Some(rest) = path.strip_prefix("/v1/runs/") {
                if let Some(run_id) = rest.strip_suffix("/events") {
                    let events = state.runs.lock().get(run_id).map(|r| r.events.clone());
                    if let Some(evs) = events {
                        let mut sse = String::new();
                        for ev in evs {
                            sse.push_str(&format!("data: {ev}\n\n"));
                        }
                        sse.push_str("data: [DONE]\n\n");
                        let _ = write_sse_response(stream, &[], &sse).await;
                    } else {
                        let _ = write_http_response(
                            stream,
                            404,
                            "application/json",
                            &[],
                            br#"{"error":"run not found"}"#,
                        )
                        .await;
                    }
                    return;
                }
                if let Some(run_id) = rest.strip_suffix("/steer") {
                    let sid = state.runs.lock().get(run_id).map(|r| r.session_id.clone());
                    let body =
                        serde_json::from_slice::<Value>(&req.body).unwrap_or_else(|_| json!({}));
                    let msg = body.get("message").and_then(Value::as_str).unwrap_or("");
                    let intr_opt = sid.as_deref().and_then(|s_id| {
                        state
                            .sessions
                            .lock()
                            .get(s_id)
                            .map(|s| Arc::clone(&s.interrupts))
                    });
                    if let Some(intr) = intr_opt {
                        let part = intr.steer(msg);
                        let resp = json!({ "run_id": run_id, "steer_id": part.ticket }).to_string();
                        let _ = write_http_response(
                            stream,
                            200,
                            "application/json",
                            &[],
                            resp.as_bytes(),
                        )
                        .await;
                        return;
                    }
                    let _ = write_http_response(
                        stream,
                        404,
                        "application/json",
                        &[],
                        br#"{"error":"run not found"}"#,
                    )
                    .await;
                    return;
                }
                if let Some(run_id) = rest.strip_suffix("/stop") {
                    let sid = state.runs.lock().get(run_id).map(|r| r.session_id.clone());
                    let intr_opt = sid.as_deref().and_then(|s_id| {
                        state
                            .sessions
                            .lock()
                            .get(s_id)
                            .map(|s| Arc::clone(&s.interrupts))
                    });
                    if let Some(intr) = intr_opt {
                        intr.interrupt(Some("api_server:stop"), false).await;
                        let resp = json!({ "run_id": run_id, "stopped": true }).to_string();
                        let _ = write_http_response(
                            stream,
                            200,
                            "application/json",
                            &[],
                            resp.as_bytes(),
                        )
                        .await;
                        return;
                    }
                    let _ = write_http_response(
                        stream,
                        404,
                        "application/json",
                        &[],
                        br#"{"error":"run not found"}"#,
                    )
                    .await;
                    return;
                }
                if req.method == "GET" {
                    let rec = state.runs.lock().get(rest).cloned();
                    if let Some(r) = rec {
                        let resp = json!({
                            "run_id": r.run_id,
                            "session_id": r.session_id,
                            "status": r.status,
                            "output_text": r.output_text,
                            "api_calls": r.api_calls,
                            "tool_iterations": r.tool_iterations,
                        })
                        .to_string();
                        let _ = write_http_response(
                            stream,
                            200,
                            "application/json",
                            &[],
                            resp.as_bytes(),
                        )
                        .await;
                    } else {
                        let _ = write_http_response(
                            stream,
                            404,
                            "application/json",
                            &[],
                            br#"{"error":"run not found"}"#,
                        )
                        .await;
                    }
                    return;
                }
            }
            if let Some(sid) = path.strip_prefix("/api/sessions/") {
                if req.method == "DELETE" {
                    let existed = state.sessions.lock().remove(sid).is_some();
                    let status = if existed { 200 } else { 404 };
                    let resp = json!({ "deleted": existed, "session_id": sid }).to_string();
                    let _ = write_http_response(
                        stream,
                        status,
                        "application/json",
                        &[],
                        resp.as_bytes(),
                    )
                    .await;
                    return;
                }
                if req.method == "GET" {
                    let info = state.sessions.lock().get(sid).map(|s| {
                        json!({
                            "session_id": s.session_id,
                            "session_key": s.session_key,
                            "model": s.model,
                            "created_at": s.created_at,
                        })
                    });
                    if let Some(v) = info {
                        let _ = write_http_response(
                            stream,
                            200,
                            "application/json",
                            &[],
                            v.to_string().as_bytes(),
                        )
                        .await;
                    } else {
                        let _ = write_http_response(
                            stream,
                            404,
                            "application/json",
                            &[],
                            br#"{"error":"session not found"}"#,
                        )
                        .await;
                    }
                    return;
                }
            }
            let _ = write_http_response(
                stream,
                404,
                "application/json",
                &[],
                br#"{"error":"not found"}"#,
            )
            .await;
        }
    }
}

fn sanitize_attachment_name(raw: &str) -> String {
    let base = std::path::Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("attachment.bin");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        "attachment.bin".to_string()
    } else {
        trimmed.chars().take(120).collect()
    }
}

/// Stream live `TurnEvent`s from `AIAgent::run_conversation_content` over SSE (`text/event-stream`)
/// for `POST /api/dashboard/chat`.
async fn handle_dashboard_chat_sse(
    stream: &mut tokio::net::TcpStream,
    state: &ApiServerState,
    dash: &DashboardState,
    req: &HttpRequest,
) {
    use tokio::io::AsyncWriteExt;

    let Ok(body) = serde_json::from_slice::<Value>(&req.body) else {
        let _ = write_http_response(
            stream,
            400,
            "application/json",
            &[],
            br#"{"error":"invalid JSON"}"#,
        )
        .await;
        return;
    };

    let profile = body
        .get("profile")
        .and_then(Value::as_str)
        .or_else(|| req.query.get("profile").map(String::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
        .to_string();

    let (prof_name, prof_dir) = match dash.resolve_profile_dir(Some(&profile)) {
        Ok(v) => v,
        Err(e) => {
            let msg = json!({ "error": e }).to_string();
            let _ = write_http_response(stream, 400, "application/json", &[], msg.as_bytes()).await;
            return;
        }
    };

    let sid = body
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("web_{}", &Uuid::new_v4().simple().to_string()[..12]));
    let model = body.get("model").and_then(Value::as_str);
    let mut text_prompt = body
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let mut image_parts: Vec<ContentPart> = Vec::new();
    let mut attachment_notes: Vec<String> = Vec::new();

    if let Some(atts) = body.get("attachments").and_then(Value::as_array) {
        let save_dir = prof_dir.join("attachments").join("web");
        if !atts.is_empty() {
            let _ = std::fs::create_dir_all(&save_dir);
        }
        for att in atts {
            let raw_name = att
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("attachment.bin");
            let mime = att
                .get("mime")
                .and_then(Value::as_str)
                .unwrap_or("application/octet-stream");
            let raw_b64 = att.get("data_base64").and_then(Value::as_str).unwrap_or("");
            // Strip optional `data:<mime>;base64,` prefix if sent by browser FileReader.
            let b64_clean = raw_b64
                .split_once("base64,")
                .map(|(_, rest)| rest)
                .unwrap_or(raw_b64)
                .trim();
            if b64_clean.is_empty() {
                continue;
            }
            let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64_clean) else {
                let _ = write_http_response(
                    stream,
                    400,
                    "application/json",
                    &[],
                    br#"{"error":"invalid base64 attachment"}"#,
                )
                .await;
                return;
            };
            if bytes.len() > MAX_WEB_ATTACHMENT_BYTES {
                let _ = write_http_response(
                    stream,
                    413,
                    "application/json",
                    &[],
                    br#"{"error":"attachment exceeds 15 MiB limit"}"#,
                )
                .await;
                return;
            }
            let safe_name = format!(
                "{}_{}",
                &Uuid::new_v4().simple().to_string()[..8],
                sanitize_attachment_name(raw_name)
            );
            let local_path = save_dir.join(&safe_name);
            if let Err(e) = std::fs::write(&local_path, &bytes) {
                let msg = json!({ "error": format!("failed to save attachment: {e}") }).to_string();
                let _ =
                    write_http_response(stream, 500, "application/json", &[], msg.as_bytes()).await;
                return;
            }
            if mime.to_ascii_lowercase().starts_with("image/") {
                image_parts.push(ContentPart::ImageUrl {
                    image_url: ImageUrl {
                        url: format!("data:{mime};base64,{b64_clean}"),
                        detail: Some("auto".to_string()),
                    },
                });
                attachment_notes.push(format!(
                    "[Attached Image: name={raw_name}, mime={mime}, size={} bytes, local_path={}]",
                    bytes.len(),
                    local_path.display()
                ));
            } else {
                attachment_notes.push(format!(
                    "[Attached File: name={raw_name}, mime={mime}, size={} bytes, local_path={}]",
                    bytes.len(),
                    local_path.display()
                ));
            }
        }
    }

    if !attachment_notes.is_empty() {
        let notes = attachment_notes.join("\n");
        if text_prompt.trim().is_empty() {
            text_prompt = notes;
        } else {
            text_prompt = format!("{text_prompt}\n\n{notes}");
        }
    }

    if text_prompt.trim().is_empty() && image_parts.is_empty() {
        let _ = write_http_response(
            stream,
            400,
            "application/json",
            &[],
            br#"{"error":"message or attachment is required"}"#,
        )
        .await;
        return;
    }

    let user_content = if image_parts.is_empty() {
        MessageContent::Text(text_prompt)
    } else {
        let mut parts = Vec::with_capacity(image_parts.len() + 1);
        parts.push(ContentPart::Text { text: text_prompt });
        parts.extend(image_parts);
        MessageContent::Parts(parts)
    };

    let (agent_arc, _, actual_model) = match state
        .get_or_create_profile_session(&prof_name, &sid, None, model)
    {
        Ok(v) => v,
        Err(e) => {
            let msg = json!({ "error": e }).to_string();
            let _ = write_http_response(stream, 500, "application/json", &[], msg.as_bytes()).await;
            return;
        }
    };

    // Write SSE response headers.
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nX-Accel-Buffering: no\r\nConnection: close\r\n\r\n";
    if stream.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    let init_evt = format!(
        "event: session\ndata: {}\n\n",
        json!({ "session_id": sid, "profile": prof_name, "model": actual_model })
    );
    if stream.write_all(init_evt.as_bytes()).await.is_err() {
        return;
    }
    let _ = stream.flush().await;

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<TurnEvent>();
    let sid_task = sid.clone();
    let agent_task = tokio::spawn(async move {
        let mut agent = agent_arc.lock().await;
        agent.set_turn_events(Some(tx.clone()));
        let res = agent.run_conversation_content(user_content).await;
        agent.set_turn_events(None);
        if let Err(ref e) = res {
            let _ = tx.send(TurnEvent::TurnError(
                hermes_types::redaction::sanitize_error_text(&e.to_string()),
            ));
        }
        (sid_task, res)
    });

    let mut emitted_text_delta = false;
    let mut emitted_terminal = false;
    while let Some(ev) = rx.recv().await {
        let frame = match ev {
            TurnEvent::ThinkingDelta(delta) => {
                format!("event: thinking\ndata: {}\n\n", json!({ "delta": delta }))
            }
            TurnEvent::TextDelta(delta) => {
                emitted_text_delta = true;
                format!("event: delta\ndata: {}\n\n", json!({ "delta": delta }))
            }
            TurnEvent::ToolStarted {
                call_id,
                name,
                args_preview,
            } => format!(
                "event: tool_start\ndata: {}\n\n",
                json!({ "call_id": call_id, "name": name, "args_preview": args_preview })
            ),
            TurnEvent::ToolFinished {
                call_id,
                name,
                ok,
                latency_ms,
            } => format!(
                "event: tool_end\ndata: {}\n\n",
                json!({ "call_id": call_id, "name": name, "ok": ok, "latency_ms": latency_ms })
            ),
            TurnEvent::SubagentUpdate { id, role, status } => format!(
                "event: subagent\ndata: {}\n\n",
                json!({ "id": id, "role": role, "status": status })
            ),
            TurnEvent::TurnFinished {
                final_text,
                tokens,
                cost_usd,
            } => {
                emitted_terminal = true;
                let mut combined = String::new();
                if !emitted_text_delta && !final_text.is_empty() {
                    combined.push_str(&format!(
                        "event: delta\ndata: {}\n\n",
                        json!({ "delta": final_text })
                    ));
                }
                combined.push_str(&format!(
                    "event: done\ndata: {}\n\n",
                    json!({
                        "session_id": sid,
                        "profile": prof_name,
                        "final_text": final_text,
                        "tokens": tokens,
                        "cost_usd": cost_usd,
                    })
                ));
                combined
            }
            TurnEvent::TurnError(err) => {
                emitted_terminal = true;
                format!("event: error\ndata: {}\n\n", json!({ "error": err }))
            }
        };
        if stream.write_all(frame.as_bytes()).await.is_err() {
            break;
        }
        let _ = stream.flush().await;
    }

    if let Ok((_, res)) = agent_task.await
        && !emitted_terminal
    {
        let fallback_frame = match res {
            Ok(out) => {
                let mut s = String::new();
                if !emitted_text_delta && !out.final_text.is_empty() {
                    s.push_str(&format!(
                        "event: delta\ndata: {}\n\n",
                        json!({ "delta": out.final_text })
                    ));
                }
                s.push_str(&format!(
                    "event: done\ndata: {}\n\n",
                    json!({
                        "session_id": sid,
                        "profile": prof_name,
                        "final_text": out.final_text,
                        "tokens": out.usage.total_tokens(),
                    })
                ));
                s
            }
            Err(e) => format!(
                "event: error\ndata: {}\n\n",
                json!({ "error": hermes_types::redaction::sanitize_error_text(&e.to_string()) })
            ),
        };
        let _ = stream.write_all(fallback_frame.as_bytes()).await;
        let _ = stream.flush().await;
    }
}
