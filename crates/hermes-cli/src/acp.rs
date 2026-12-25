//! `hermes-acp` / `hermes acp` Agent Client Protocol (ACP) stdio JSON-RPC 2.0 server
//! mirrored from `./reference/hermes-agent/acp_adapter/`.
//!
//! - Wired to real `AIAgent::run_conversation` via an injectable `AgentFactory`
//! - `session/cancel` cancels the active session's `InterruptController`
//! - Hard invariant: **stdout is 100% reserved for valid newline-delimited JSON-RPC 2.0 frames**;
//!   all diagnostics and logs go strictly to `stderr`.

use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;

use hermes_core::agent::{AIAgent, AgentConfig};
use hermes_core::interrupt::InterruptController;
use hermes_memory::files::MemoryStore;
use hermes_memory::sqlite::SessionDb;
use hermes_sandbox::local::LocalBackend;
use hermes_tools::builtin::todo::TodoStore;
use hermes_tools::builtin::{CoreToolDeps, register_core_tools};
use hermes_tools::registry::ToolRegistry;
use hermes_types::config::{HermesConfig, load_dotenv_file};
use hermes_types::paths::HermesPaths;
use hermes_types::traits::ToolDispatcher;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

use crate::build_transport;

pub const ACP_PROTOCOL_VERSION: &str = "2025-03-26";

/// Injectable factory constructing a live `AIAgent` for a given `session_id` and optional `model`.
pub type AgentFactory =
    Arc<dyn Fn(&str, Option<&str>) -> Result<AIAgent, String> + Send + Sync + 'static>;

/// Default production `AgentFactory` loading `HermesPaths`, `HermesConfig`, `SessionDb`,
/// `MemoryStore`, `ToolRegistry`, and `build_transport`.
pub fn default_agent_factory() -> AgentFactory {
    Arc::new(|session_id: &str, model_override: Option<&str>| {
        let paths = HermesPaths::resolve(None).map_err(|e| e.to_string())?;
        let cfg = HermesConfig::load(&paths).map_err(|e| e.to_string())?;
        let dotenv = load_dotenv_file(&paths.env_path()).unwrap_or_default();
        let transport = build_transport(&cfg, None, None, &dotenv)?;
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let model = model_override
            .map(str::to_string)
            .unwrap_or_else(|| cfg.model.default.clone());

        let db = Arc::new(
            SessionDb::open(paths.state_db_path(), &cfg.database).map_err(|e| e.to_string())?,
        );
        let _ = db.create_session(
            session_id,
            "acp",
            Some("acp"),
            None,
            None,
            Some(model.as_str()),
            None,
            None,
        );
        let mut mem = MemoryStore::new(
            paths.memories_dir(),
            cfg.memory.memory_char_limit,
            cfg.memory.user_char_limit,
        );
        let _ = mem.load_from_disk();
        let shared_mem = Arc::new(Mutex::new(mem.clone()));

        let backend = Arc::new(LocalBackend::new(&cwd));
        let registry = Arc::new(ToolRegistry::new());
        let _ = register_core_tools(
            &registry,
            CoreToolDeps {
                backend,
                memory: shared_mem,
                session_db: Arc::clone(&db),
                skill_roots: Vec::new(),
                skills_create_dir: paths.skills_dir(),
                guard_agent_created_skills: cfg.skills.guard_agent_created,
                approval_gate: None,
                subagent_runner: None,
                auxiliary_llm: None,
                clarify_handler: None,
                todo_store: Arc::new(TodoStore::new()),
                web_search_base_url: None,
            },
        );

        let agent_cfg = AgentConfig {
            model,
            platform: "acp".to_string(),
            cwd,
            enabled_toolsets: vec!["hermes-acp".to_string()],
            context_length: cfg.model.context_length.unwrap_or(200_000) as usize,
            max_tokens: Some(8192),
            temperature: None,
            reasoning_effort: None,
            streaming: cfg.model.streaming,
            max_iterations: None,
            run_budget_seconds: None,
            is_subagent: false,
            compression: cfg.compression.clone(),
            memory_nudge_interval: cfg.memory.nudge_interval,
            skill_nudge_interval: cfg.skills.creation_nudge_interval,
        };

        Ok(AIAgent::new(agent_cfg, transport, None)
            .with_session_id(session_id)
            .with_tool_dispatcher(registry as Arc<dyn ToolDispatcher>)
            .with_session_db(db)
            .with_memory_store(mem))
    })
}

struct AcpSession {
    agent: Arc<AsyncMutex<AIAgent>>,
    interrupts: Arc<InterruptController>,
}

/// Stateful ACP JSON-RPC dispatcher backed by real `AIAgent` sessions.
pub struct AcpServer {
    initialized: bool,
    factory: AgentFactory,
    sessions: BTreeMap<String, AcpSession>,
}

impl AcpServer {
    pub fn new(factory: AgentFactory) -> Self {
        Self {
            initialized: false,
            factory,
            sessions: BTreeMap::new(),
        }
    }

    /// Process a single JSON-RPC 2.0 request and return `(notifications, optional_response)`.
    pub async fn handle_message(&mut self, msg: &Value) -> (Vec<Value>, Option<Value>) {
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let id = msg.get("id").cloned();
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        let Some(req_id) = id else {
            return (Vec::new(), None);
        };

        let mut notifications = Vec::new();
        let res: Result<Value, (i64, String)> = match method {
            "initialize" => {
                self.initialized = true;
                Ok(json!({
                    "protocolVersion": ACP_PROTOCOL_VERSION,
                    "agentInfo": {
                        "name": "hermes-acp",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "capabilities": {
                        "streaming": true,
                        "tools": true,
                        "cancellation": true,
                    }
                }))
            }
            "ping" | "health" | "healthcheck" => Ok(json!({ "ok": true })),
            "session/new" => {
                let sid = params
                    .get("sessionId")
                    .or_else(|| params.get("session_id"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        format!("acp_{}", &Uuid::new_v4().simple().to_string()[..8])
                    });
                let model = params.get("model").and_then(Value::as_str);
                match (self.factory)(&sid, model) {
                    Ok(agent) => {
                        let interrupts = Arc::clone(&agent.interrupts);
                        self.sessions.insert(
                            sid.clone(),
                            AcpSession {
                                agent: Arc::new(AsyncMutex::new(agent)),
                                interrupts,
                            },
                        );
                        Ok(json!({ "sessionId": sid }))
                    }
                    Err(e) => Err((-32000, format!("failed to initialize ACP agent: {e}"))),
                }
            }
            "session/prompt" => {
                let sid = params
                    .get("sessionId")
                    .or_else(|| params.get("session_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let prompt = params
                    .get("prompt")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        params
                            .get("prompt")
                            .and_then(Value::as_array)
                            .and_then(|arr| arr.first())
                            .and_then(|p| p.get("text"))
                            .and_then(Value::as_str)
                    })
                    .unwrap_or("");

                if let Some(sess) = self.sessions.get(sid) {
                    let agent_arc = Arc::clone(&sess.agent);
                    let mut agent = agent_arc.lock().await;
                    match agent.run_conversation(prompt).await {
                        Ok(outcome) => {
                            notifications.push(json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": sid,
                                    "update": {
                                        "sessionUpdate": "agent_message_chunk",
                                        "content": { "type": "text", "text": outcome.final_text }
                                    }
                                }
                            }));
                            Ok(json!({
                                "sessionId": sid,
                                "stopReason": "end_turn",
                                "text": outcome.final_text,
                                "apiCalls": outcome.api_calls,
                                "toolIterations": outcome.tool_iterations,
                            }))
                        }
                        Err(e) => Err((-32001, format!("agent turn failed: {e}"))),
                    }
                } else {
                    Err((-32004, format!("unknown ACP session '{sid}'")))
                }
            }
            "session/cancel" => {
                let sid = params
                    .get("sessionId")
                    .or_else(|| params.get("session_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if let Some(sess) = self.sessions.get(sid) {
                    sess.interrupts
                        .interrupt(Some("acp:session/cancel"), false)
                        .await;
                    notifications.push(json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": sid,
                            "update": { "sessionUpdate": "cancelled" }
                        }
                    }));
                    Ok(json!({ "sessionId": sid, "cancelled": true }))
                } else {
                    Err((-32004, format!("unknown ACP session '{sid}'")))
                }
            }
            other => Err((-32601, format!("Method not found: {other}"))),
        };

        let response = match res {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": req_id, "result": result }),
            Err((code, message)) => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": code, "message": message },
            }),
        };

        (notifications, Some(response))
    }
}

/// Run the line-delimited stdio JSON-RPC 2.0 loop for `hermes-acp` / `hermes acp`.
/// All diagnostic messages are emitted strictly to `stderr`; `stdout` carries ONLY JSON-RPC.
pub fn run_acp_stdio_server() -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(8 * 1024 * 1024)
        .build()
        .map_err(|e| format!("failed to build ACP async runtime: {e}"))?;

    let mut stderr = io::stderr();
    let _ = writeln!(
        stderr,
        "[hermes-acp] started v{} (stdout reserved for JSON-RPC)",
        env!("CARGO_PKG_VERSION")
    );
    let _ = stderr.flush();

    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut server = AcpServer::new(default_agent_factory());

    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let parse_err = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                let _ = writeln!(stdout, "{parse_err}");
                let _ = stdout.flush();
                continue;
            }
        };

        let (notifications, response) = rt.block_on(server.handle_message(&msg));
        for notif in notifications {
            writeln!(stdout, "{notif}").map_err(|e| format!("stdout write failed: {e}"))?;
        }
        if let Some(resp) = response {
            writeln!(stdout, "{resp}").map_err(|e| format!("stdout write failed: {e}"))?;
        }
        stdout
            .flush()
            .map_err(|e| format!("stdout flush failed: {e}"))?;
    }

    let _ = writeln!(stderr, "[hermes-acp] stdin EOF; exiting cleanly");
    Ok(())
}
