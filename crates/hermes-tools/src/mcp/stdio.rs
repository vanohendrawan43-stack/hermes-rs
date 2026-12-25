//! Native async `stdio` MCP transport with `kill_on_drop(true)`, orphan PID ledger,
//! line-delimited JSON-RPC 2.0 framing, and isolated stderr capture.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use hermes_types::config::McpServerConfig;
use hermes_types::{HermesError, Result};
use parking_lot::Mutex;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex as AsyncMutex, broadcast, oneshot};

use crate::mcp::protocol::{
    JsonRpcId, JsonRpcMessage, JsonRpcNotification, JsonRpcRequest, McpNotification, McpTransport,
    mcp_err,
};

const MAX_STDERR_LINES: usize = 200;

/// Global ledger of active MCP stdio child PIDs for orphan tracking and cleanup.
fn orphan_pid_ledger() -> &'static Mutex<HashMap<u32, String>> {
    static LEDGER: OnceLock<Mutex<HashMap<u32, String>>> = OnceLock::new();
    LEDGER.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Snapshot of currently tracked stdio MCP child PIDs (`pid -> server_name`).
pub fn tracked_stdio_pids() -> BTreeMap<u32, String> {
    orphan_pid_ledger()
        .lock()
        .iter()
        .map(|(&pid, name)| (pid, name.clone()))
        .collect()
}

/// Line-delimited JSON-RPC 2.0 transport over a supervised child process's stdin/stdout.
pub struct StdioTransport {
    server_name: String,
    child_pid: Option<u32>,
    child: Arc<AsyncMutex<Option<Child>>>,
    stdin: Arc<AsyncMutex<ChildStdin>>,
    next_id: AtomicU64,
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value>>>>>,
    alive: Arc<AtomicBool>,
    stderr_ring: Arc<Mutex<VecDeque<String>>>,
    notif_tx: broadcast::Sender<McpNotification>,
    stdout_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    stderr_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl StdioTransport {
    /// Spawn a stdio MCP server process and start background stdout/stderr reader tasks.
    pub fn spawn(server_name: impl Into<String>, config: &McpServerConfig) -> Result<Self> {
        let server_name = server_name.into();
        let command = config
            .command
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                HermesError::Config(format!(
                    "MCP stdio server '{server_name}' is missing `command`"
                ))
            })?;

        let mut cmd = Command::new(command);
        cmd.args(&config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        if let Some(cwd) = &config.cwd
            && !cwd.trim().is_empty()
        {
            cmd.current_dir(cwd);
        }
        for (k, v) in &config.env {
            cmd.env(k, v);
        }

        let mut child = cmd.spawn().map_err(|e| {
            mcp_err(
                &server_name,
                format!("failed to spawn MCP stdio server '{server_name}' ({command}): {e}"),
            )
        })?;

        let child_pid = child.id();
        if let Some(pid) = child_pid {
            orphan_pid_ledger().lock().insert(pid, server_name.clone());
        }

        let stdin = child.stdin.take().ok_or_else(|| {
            mcp_err(
                &server_name,
                format!("MCP stdio server '{server_name}' missing piped stdin"),
            )
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            mcp_err(
                &server_name,
                format!("MCP stdio server '{server_name}' missing piped stdout"),
            )
        })?;
        let stderr = child.stderr.take();

        let pending: Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let stderr_ring: Arc<Mutex<VecDeque<String>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(MAX_STDERR_LINES)));
        let (notif_tx, _) = broadcast::channel(128);

        // Stdout JSON-RPC reader task.
        let pending_reader = Arc::clone(&pending);
        let alive_reader = Arc::clone(&alive);
        let notif_reader = notif_tx.clone();
        let srv_for_stdout = server_name.clone();
        let stdout_task = tokio::spawn(async move {
            let mut reader = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<JsonRpcMessage>(trimmed) else {
                    continue;
                };
                if let Some(id) = msg.id {
                    let key = id.to_string();
                    if let Some(tx) = pending_reader.lock().remove(&key) {
                        if let Some(err) = msg.error {
                            let _ = tx.send(Err(mcp_err(
                                &srv_for_stdout,
                                format!(
                                    "MCP JSON-RPC error {} from '{}': {}",
                                    err.code, srv_for_stdout, err.message
                                ),
                            )));
                        } else {
                            let _ = tx.send(Ok(msg.result.unwrap_or(Value::Null)));
                        }
                    }
                } else if let Some(method) = msg.method {
                    let _ = notif_reader.send(McpNotification {
                        method,
                        params: msg.params,
                    });
                }
            }
            alive_reader.store(false, Ordering::SeqCst);
            let mut map = pending_reader.lock();
            for (_, tx) in map.drain() {
                let _ = tx.send(Err(mcp_err(
                    &srv_for_stdout,
                    format!("MCP stdio server '{srv_for_stdout}' closed stdout before responding"),
                )));
            }
        });

        // Stderr capture task (isolated from stdout).
        let stderr_task = stderr.map(|err_pipe| {
            let ring = Arc::clone(&stderr_ring);
            tokio::spawn(async move {
                let mut reader = BufReader::new(err_pipe).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let mut guard = ring.lock();
                    if guard.len() >= MAX_STDERR_LINES {
                        guard.pop_front();
                    }
                    guard.push_back(line);
                }
            })
        });

        Ok(Self {
            server_name,
            child_pid,
            child: Arc::new(AsyncMutex::new(Some(child))),
            stdin: Arc::new(AsyncMutex::new(stdin)),
            next_id: AtomicU64::new(1),
            pending,
            alive,
            stderr_ring,
            notif_tx,
            stdout_task: Mutex::new(Some(stdout_task)),
            stderr_task: Mutex::new(stderr_task),
        })
    }

    /// Return recent captured stderr lines from the MCP child process.
    pub fn recent_stderr(&self) -> Vec<String> {
        self.stderr_ring.lock().iter().cloned().collect()
    }

    async fn write_line(&self, payload: &str) -> Result<()> {
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(payload.as_bytes()).await.map_err(|e| {
            self.alive.store(false, Ordering::SeqCst);
            mcp_err(
                &self.server_name,
                format!(
                    "MCP stdio server '{}' stdin write failed: {e}",
                    self.server_name
                ),
            )
        })?;
        stdin.write_all(b"\n").await.map_err(|e| {
            self.alive.store(false, Ordering::SeqCst);
            mcp_err(
                &self.server_name,
                format!(
                    "MCP stdio server '{}' stdin newline failed: {e}",
                    self.server_name
                ),
            )
        })?;
        stdin.flush().await.map_err(|e| {
            self.alive.store(false, Ordering::SeqCst);
            mcp_err(
                &self.server_name,
                format!(
                    "MCP stdio server '{}' stdin flush failed: {e}",
                    self.server_name
                ),
            )
        })?;
        Ok(())
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
        if let Some(pid) = self.child_pid {
            orphan_pid_ledger().lock().remove(&pid);
        }
        if let Some(handle) = self.stdout_task.lock().take() {
            handle.abort();
        }
        if let Some(handle) = self.stderr_task.lock().take() {
            handle.abort();
        }
        if let Ok(mut guard) = self.child.try_lock()
            && let Some(mut child) = guard.take()
        {
            let _ = child.start_kill();
        }
    }
}

#[async_trait]
impl McpTransport for StdioTransport {
    async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value> {
        if !self.is_alive() {
            return Err(mcp_err(
                &self.server_name,
                format!("MCP stdio server '{}' is not running", self.server_name),
            ));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = JsonRpcRequest::new(id, method, params);
        let line = serde_json::to_string(&req)?;
        let key = JsonRpcId::Number(id).to_string();

        let (tx, rx) = oneshot::channel();
        self.pending.lock().insert(key.clone(), tx);

        if let Err(err) = self.write_line(&line).await {
            self.pending.lock().remove(&key);
            return Err(err);
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(mcp_err(
                &self.server_name,
                format!(
                    "MCP stdio server '{}' response channel closed for '{method}'",
                    self.server_name
                ),
            )),
            Err(_) => {
                self.pending.lock().remove(&key);
                Err(mcp_err(
                    &self.server_name,
                    format!(
                        "MCP stdio server '{}' timed out after {}s on '{method}'",
                        self.server_name,
                        timeout.as_secs()
                    ),
                ))
            }
        }
    }

    async fn notify(&self, method: &str, params: Option<Value>) -> Result<()> {
        if !self.is_alive() {
            return Err(mcp_err(
                &self.server_name,
                format!("MCP stdio server '{}' is not running", self.server_name),
            ));
        }
        let notif = JsonRpcNotification::new(method, params);
        let line = serde_json::to_string(&notif)?;
        self.write_line(&line).await
    }

    async fn close(&self) -> Result<()> {
        self.alive.store(false, Ordering::SeqCst);
        if let Some(pid) = self.child_pid {
            orphan_pid_ledger().lock().remove(&pid);
        }
        if let Some(handle) = self.stdout_task.lock().take() {
            handle.abort();
        }
        if let Some(handle) = self.stderr_task.lock().take() {
            handle.abort();
        }
        let mut child_guard = self.child.lock().await;
        if let Some(mut child) = child_guard.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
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
        map.insert("transport".to_string(), "stdio".to_string());
        if let Some(pid) = self.child_pid {
            map.insert("pid".to_string(), pid.to_string());
        }
        map
    }
}
