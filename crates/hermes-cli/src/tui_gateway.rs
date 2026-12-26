//! Authenticated WebSocket + JSON-RPC 2.0 `tui_gateway` server
//! mirrored from `./reference/hermes-agent/tui_gateway/` (`ws.py`, `server.py`).
//!
//! - Wired to real `AIAgent::run_conversation` via an injectable `AgentFactory`
//! - `session.cancel` and `session.steer` directly drive each session's `InterruptController`
//! - Default bind `127.0.0.1` with Bearer / `?token=` handshake authentication (401 on mismatch)
//! - Emits `gateway.ready` immediately upon WebSocket accept
//! - Exposes `GatewayDesktopUiBridge` implementing `DesktopUiBridge` so all 11 `desktop_ui`
//!   tools broadcast real-time JSON-RPC events to connected TUI/Desktop/Web clients.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use hermes_core::agent::{AIAgent, TurnEvent};
use hermes_core::interrupt::InterruptController;
use hermes_dashboard::approvals::DashboardApprovalQueue;
use hermes_tools::builtin::desktop::DesktopUiBridge;
use hermes_types::Result as HermesResult;
use hermes_types::traits::ToolContext;
use parking_lot::{Mutex, RwLock};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::net::TcpListener;
use tokio::sync::{Mutex as AsyncMutex, broadcast, mpsc};
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use uuid::Uuid;

use crate::acp::{AgentFactory, default_agent_factory};

struct GatewaySession {
    id: String,
    model: String,
    agent: Arc<AsyncMutex<AIAgent>>,
    interrupts: Arc<InterruptController>,
}

/// Shared state for a running `TuiGatewayServer` and its `GatewayDesktopUiBridge`.
pub struct TuiGatewayState {
    auth_token: String,
    factory: RwLock<AgentFactory>,
    sessions: Mutex<BTreeMap<String, GatewaySession>>,
    approvals: Mutex<BTreeMap<String, String>>,
    approval_queue: RwLock<Option<Arc<DashboardApprovalQueue>>>,
    event_tx: broadcast::Sender<String>,
}

impl TuiGatewayState {
    pub fn new(auth_token: impl Into<String>, factory: AgentFactory) -> Self {
        let (event_tx, _) = broadcast::channel(256);
        Self {
            auth_token: auth_token.into(),
            factory: RwLock::new(factory),
            sessions: Mutex::new(BTreeMap::new()),
            approvals: Mutex::new(BTreeMap::new()),
            approval_queue: RwLock::new(None),
            event_tx,
        }
    }

    /// Replace the `AgentFactory` (used to inject `GatewayDesktopUiBridge` after server creation).
    pub fn set_factory(&self, factory: AgentFactory) {
        *self.factory.write() = factory;
    }

    /// Attach a `DashboardApprovalQueue` so `approval.respond` resolves live pending approvals.
    pub fn set_approval_queue(&self, queue: Arc<DashboardApprovalQueue>) {
        *self.approval_queue.write() = Some(queue);
    }

    /// Broadcast a JSON-RPC 2.0 notification frame to all connected WebSocket clients.
    pub fn broadcast_notification(&self, method: &str, params: Value) {
        let frame = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let _ = self.event_tx.send(frame.to_string());
    }

    /// Dispatch a single JSON-RPC 2.0 request against real `AIAgent` sessions.
    pub async fn dispatch_rpc(&self, req: &Value) -> Value {
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        let result = match method {
            "ping" => Ok(json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") })),
            "session.create" => {
                let id_str = params
                    .get("session_id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("gw_{}", &Uuid::new_v4().simple().to_string()[..8]));
                let model_opt = params.get("model").and_then(Value::as_str);
                let created = {
                    let factory = self.factory.read();
                    (factory)(&id_str, model_opt)
                };
                match created {
                    Ok(agent) => {
                        let model = agent.config.model.clone();
                        let interrupts = Arc::clone(&agent.interrupts);
                        self.sessions.lock().insert(
                            id_str.clone(),
                            GatewaySession {
                                id: id_str.clone(),
                                model: model.clone(),
                                agent: Arc::new(AsyncMutex::new(agent)),
                                interrupts,
                            },
                        );
                        self.broadcast_notification(
                            "session.created",
                            json!({ "session_id": id_str, "model": model }),
                        );
                        Ok(json!({ "session_id": id_str, "model": model }))
                    }
                    Err(e) => Err((-32000, format!("failed to create session agent: {e}"))),
                }
            }
            "session.list" => {
                let list: Vec<Value> = self
                    .sessions
                    .lock()
                    .values()
                    .map(|s| {
                        json!({
                            "session_id": s.id,
                            "model": s.model,
                        })
                    })
                    .collect();
                Ok(json!({ "sessions": list }))
            }
            "session.prompt" => {
                let sid = params
                    .get("session_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let prompt = params.get("prompt").and_then(Value::as_str).unwrap_or("");
                let agent_opt = self.sessions.lock().get(sid).map(|s| Arc::clone(&s.agent));

                if let Some(agent_arc) = agent_opt {
                    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<TurnEvent>();
                    let event_tx = self.event_tx.clone();
                    let sid_owned = sid.to_string();
                    let streamed_any = Arc::new(AtomicBool::new(false));
                    let streamed_flag = Arc::clone(&streamed_any);

                    let forwarder = tokio::spawn(async move {
                        while let Some(ev) = ev_rx.recv().await {
                            let frame = match ev {
                                TurnEvent::TextDelta(delta) => {
                                    streamed_flag.store(true, Ordering::SeqCst);
                                    Some((
                                        "turn.delta",
                                        json!({ "session_id": sid_owned, "delta": delta }),
                                    ))
                                }
                                TurnEvent::ThinkingDelta(delta) => Some((
                                    "turn.thinking",
                                    json!({ "session_id": sid_owned, "delta": delta }),
                                )),
                                TurnEvent::ToolStarted {
                                    call_id,
                                    name,
                                    args_preview,
                                } => Some((
                                    "tool.started",
                                    json!({
                                        "session_id": sid_owned,
                                        "call_id": call_id,
                                        "name": name,
                                        "args_preview": args_preview,
                                    }),
                                )),
                                TurnEvent::ToolFinished {
                                    call_id,
                                    name,
                                    ok,
                                    latency_ms,
                                } => Some((
                                    "tool.finished",
                                    json!({
                                        "session_id": sid_owned,
                                        "call_id": call_id,
                                        "name": name,
                                        "ok": ok,
                                        "latency_ms": latency_ms,
                                    }),
                                )),
                                TurnEvent::SubagentUpdate { id, role, status } => Some((
                                    "subagent.update",
                                    json!({
                                        "session_id": sid_owned,
                                        "id": id,
                                        "role": role,
                                        "status": status,
                                    }),
                                )),
                                TurnEvent::TurnFinished { .. } | TurnEvent::TurnError(_) => None,
                            };
                            if let Some((method, params)) = frame {
                                let msg = json!({
                                    "jsonrpc": "2.0",
                                    "method": method,
                                    "params": params,
                                });
                                let _ = event_tx.send(msg.to_string());
                            }
                        }
                    });

                    let run_res = {
                        let mut agent = agent_arc.lock().await;
                        agent.set_turn_events(Some(ev_tx));
                        let res = agent.run_conversation(prompt).await;
                        agent.set_turn_events(None);
                        res
                    };
                    let _ = forwarder.await;

                    match run_res {
                        Ok(outcome) => {
                            if !streamed_any.load(Ordering::SeqCst)
                                && !outcome.final_text.is_empty()
                            {
                                self.broadcast_notification(
                                    "turn.delta",
                                    json!({ "session_id": sid, "delta": outcome.final_text }),
                                );
                            }
                            self.broadcast_notification(
                                "turn.completed",
                                json!({
                                    "session_id": sid,
                                    "text": outcome.final_text,
                                    "api_calls": outcome.api_calls,
                                    "tool_iterations": outcome.tool_iterations,
                                }),
                            );
                            Ok(json!({
                                "session_id": sid,
                                "status": "completed",
                                "text": outcome.final_text,
                                "api_calls": outcome.api_calls,
                                "tool_iterations": outcome.tool_iterations,
                            }))
                        }
                        Err(e) => Err((-32001, format!("agent turn failed: {e}"))),
                    }
                } else {
                    Err((-32004, format!("unknown session '{sid}'")))
                }
            }
            "session.cancel" => {
                let sid = params
                    .get("session_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let intr_opt = self
                    .sessions
                    .lock()
                    .get(sid)
                    .map(|s| Arc::clone(&s.interrupts));
                if let Some(interrupts) = intr_opt {
                    interrupts
                        .interrupt(Some("tui_gateway:cancel"), false)
                        .await;
                    self.broadcast_notification("turn.cancelled", json!({ "session_id": sid }));
                    Ok(json!({ "session_id": sid, "cancelled": true }))
                } else {
                    Err((-32004, format!("unknown session '{sid}'")))
                }
            }
            "session.steer" => {
                let sid = params
                    .get("session_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let message = params.get("message").and_then(Value::as_str).unwrap_or("");
                let intr_opt = self
                    .sessions
                    .lock()
                    .get(sid)
                    .map(|s| Arc::clone(&s.interrupts));
                if let Some(interrupts) = intr_opt {
                    let receipt = interrupts.steer(message);
                    self.broadcast_notification(
                        "turn.steered",
                        json!({
                            "session_id": sid,
                            "message": message,
                            "steer_id": receipt.ticket,
                        }),
                    );
                    Ok(json!({ "session_id": sid, "steer_id": receipt.ticket }))
                } else {
                    Err((-32004, format!("unknown session '{sid}'")))
                }
            }
            "approval.respond" => {
                let req_id = params
                    .get("request_id")
                    .and_then(Value::as_str)
                    .unwrap_or("default");
                let decision = params
                    .get("decision")
                    .and_then(Value::as_str)
                    .unwrap_or("deny");
                self.approvals
                    .lock()
                    .insert(req_id.to_string(), decision.to_string());
                if let Some(queue) = self.approval_queue.read().as_ref() {
                    let allow = decision.eq_ignore_ascii_case("allow")
                        || decision.eq_ignore_ascii_case("allow_once")
                        || decision.eq_ignore_ascii_case("allow_session");
                    let _ = queue.resolve(req_id, if allow { "allow" } else { "deny" });
                }
                self.broadcast_notification(
                    "approval.resolved",
                    json!({ "request_id": req_id, "decision": decision }),
                );
                Ok(json!({ "request_id": req_id, "decision": decision }))
            }
            other => Err((-32601, format!("Method not found: {other}"))),
        };

        match result {
            Ok(res) => json!({ "jsonrpc": "2.0", "id": id, "result": res }),
            Err((code, message)) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": code, "message": message },
            }),
        }
    }
}

/// `DesktopUiBridge` implementation forwarding all 11 `desktop_ui` tools over `tui_gateway`.
pub struct GatewayDesktopUiBridge {
    state: Arc<TuiGatewayState>,
}

impl GatewayDesktopUiBridge {
    pub fn new(state: Arc<TuiGatewayState>) -> Self {
        Self { state }
    }
}

#[async_trait]
impl DesktopUiBridge for GatewayDesktopUiBridge {
    async fn invoke(&self, action: &str, args: Value, ctx: &ToolContext) -> HermesResult<Value> {
        let payload = json!({
            "session_id": ctx.session_id,
            "action": action,
            "args": args,
        });
        self.state
            .broadcast_notification("desktop.ui.event", payload.clone());
        Ok(json!({
            "status": "dispatched",
            "via": "tui_gateway",
            "event": payload,
        }))
    }
}

fn check_ws_auth(req: &Request, expected_token: &str) -> bool {
    if expected_token.is_empty() {
        return true;
    }
    if let Some(auth) = req.headers().get("authorization")
        && let Ok(s) = auth.to_str()
        && let Some(bearer) = s.strip_prefix("Bearer ")
        && bearer.trim() == expected_token
    {
        return true;
    }
    if let Some(query) = req.uri().query() {
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && k == "token"
                && v == expected_token
            {
                return true;
            }
        }
    }
    false
}

/// Running WebSocket `tui_gateway` server handle.
pub struct TuiGatewayServer {
    pub addr: SocketAddr,
    pub state: Arc<TuiGatewayState>,
    task: tokio::task::JoinHandle<()>,
}

impl TuiGatewayServer {
    /// Start `tui_gateway` using the default production `AgentFactory`.
    pub async fn start(
        bind_addr: &str,
        auth_token: impl Into<String>,
    ) -> std::result::Result<Self, String> {
        Self::start_with_factory(bind_addr, auth_token, default_agent_factory()).await
    }

    /// Start `tui_gateway` with a custom `AgentFactory` (for tests or custom runtimes).
    pub async fn start_with_factory(
        bind_addr: &str,
        auth_token: impl Into<String>,
        factory: AgentFactory,
    ) -> std::result::Result<Self, String> {
        let listener = TcpListener::bind(bind_addr)
            .await
            .map_err(|e| format!("failed to bind tui_gateway on '{bind_addr}': {e}"))?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let state = Arc::new(TuiGatewayState::new(auth_token, factory));
        let state_loop = Arc::clone(&state);

        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let st = Arc::clone(&state_loop);
                tokio::spawn(async move {
                    let expected = st.auth_token.clone();
                    let callback =
                        |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
                            if check_ws_auth(req, &expected) {
                                Ok(resp)
                            } else {
                                let mut err = ErrorResponse::new(Some("Unauthorized".to_string()));
                                *err.status_mut() = StatusCode::UNAUTHORIZED;
                                Err(err)
                            }
                        };
                    let Ok(ws_stream) = accept_hdr_async(stream, callback).await else {
                        return;
                    };

                    let (mut ws_tx, mut ws_rx) = ws_stream.split();
                    let ready = json!({
                        "jsonrpc": "2.0",
                        "method": "gateway.ready",
                        "params": { "version": env!("CARGO_PKG_VERSION") }
                    });
                    if ws_tx
                        .send(WsMessage::Text(ready.to_string().into()))
                        .await
                        .is_err()
                    {
                        return;
                    }

                    let mut rx_events = st.event_tx.subscribe();
                    let (rpc_reply_tx, mut rpc_reply_rx) = mpsc::unbounded_channel::<String>();
                    loop {
                        tokio::select! {
                            incoming = ws_rx.next() => {
                                let Some(Ok(msg)) = incoming else { break; };
                                match msg {
                                    WsMessage::Text(txt) => {
                                        if let Ok(req_val) = serde_json::from_str::<Value>(&txt) {
                                            let st_rpc = Arc::clone(&st);
                                            let reply_tx = rpc_reply_tx.clone();
                                            tokio::spawn(async move {
                                                let reply = st_rpc.dispatch_rpc(&req_val).await;
                                                let _ = reply_tx.send(reply.to_string());
                                            });
                                        }
                                    }
                                    WsMessage::Close(_) => break,
                                    _ => {}
                                }
                            }
                            Some(reply_frame) = rpc_reply_rx.recv() => {
                                if ws_tx.send(WsMessage::Text(reply_frame.into())).await.is_err() {
                                    break;
                                }
                            }
                            ev = rx_events.recv() => {
                                if let Ok(frame) = ev
                                    && ws_tx.send(WsMessage::Text(frame.into())).await.is_err()
                                {
                                    break;
                                }
                            }
                        }
                    }
                });
            }
        });

        Ok(Self { addr, state, task })
    }

    pub fn ws_url(&self) -> String {
        format!("ws://{}/api/ws", self.addr)
    }

    pub fn desktop_bridge(&self) -> Arc<GatewayDesktopUiBridge> {
        Arc::new(GatewayDesktopUiBridge::new(Arc::clone(&self.state)))
    }

    pub fn shutdown(self) {
        self.task.abort();
    }
}
