//! Terminal execution backends (`TerminalBackend` trait + Local Windows/POSIX,
//! Docker via `bollard`, pure-Rust SSH via `russh`, Modal direct & managed,
//! Daytona, Vercel Sandbox, and bound Device backend).

pub mod daytona;
pub mod device;
pub mod docker;
pub mod local;
pub mod modal;
pub mod ssh;
pub mod vercel;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Exit code returned when a command exceeds its execution timeout (`124`, GNU `timeout`).
pub const EXIT_CODE_TIMEOUT: i32 = 124;
/// Exit code returned when a command is interrupted via `CancellationToken` (`130`, SIGINT).
pub const EXIT_CODE_INTERRUPTED: i32 = 130;

/// Errors returned by `TerminalBackend` implementations.
#[derive(Debug, Error)]
pub enum SandboxError {
    /// Infrastructure/connection failure (Docker daemon down, SSH unreachable, etc.).
    /// Never used for a command that merely exited nonzero.
    #[error("environment connection error: {reason}")]
    Connection { reason: String, retry_hint: String },

    #[error("file fetch error: {0}")]
    FileFetch(String),

    #[error("security policy refused: {0}")]
    PolicyRefused(String),

    #[error("process error: {0}")]
    Process(String),

    #[error("configuration error: {0}")]
    Config(String),

    #[error("HTTP error ({status}): {message}")]
    Http { status: u16, message: String },

    #[error("network error: {0}")]
    Network(#[from] reqwest::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub type SandboxResult<T> = std::result::Result<T, SandboxError>;

/// Parameters for a single `TerminalBackend::execute` invocation.
#[derive(Debug, Clone)]
pub struct ExecRequest {
    pub command: String,
    pub cwd: Option<String>,
    pub timeout: Duration,
    pub stdin_data: Option<String>,
    pub env: BTreeMap<String, String>,
    pub cancel: CancellationToken,
}

impl ExecRequest {
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            cwd: None,
            timeout: Duration::from_secs(120),
            stdin_data: None,
            env: BTreeMap::new(),
            cancel: CancellationToken::new(),
        }
    }
}

/// Output returned by `TerminalBackend::execute`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecOutput {
    pub output: String,
    pub returncode: i32,
    pub timed_out: bool,
    pub interrupted: bool,
    pub cwd: Option<String>,
}

/// Status snapshot of a long-lived background process (`process_manage`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessStatus {
    pub id: String,
    pub command: String,
    pub running: bool,
    pub exit_code: Option<i32>,
    pub output: String,
}

/// Unified async execution backend trait (`terminal_backends/environment.py::BaseEnvironment`).
#[async_trait]
pub trait TerminalBackend: Send + Sync {
    fn backend_name(&self) -> &str;

    fn is_local(&self) -> bool {
        false
    }

    fn uses_host_filesystem(&self) -> bool {
        false
    }

    fn cwd(&self) -> String;

    /// Execute a command with spawn-per-call env snapshot & CWD persistence.
    async fn execute(&self, request: ExecRequest) -> SandboxResult<ExecOutput>;

    /// Fetch full file bytes from the backend filesystem.
    async fn fetch_file(&self, remote_path: &str) -> SandboxResult<Vec<u8>>;

    /// Fetch file bytes in chunks of `chunk_bytes`.
    async fn fetch_file_chunks(
        &self,
        remote_path: &str,
        chunk_bytes: usize,
    ) -> SandboxResult<Vec<Vec<u8>>> {
        let data = self.fetch_file(remote_path).await?;
        let size = chunk_bytes.max(1);
        Ok(data.chunks(size).map(|c| c.to_vec()).collect())
    }

    /// Resolve canonical path on the backend filesystem.
    async fn fetch_realpath(&self, remote_path: &str) -> SandboxResult<String>;

    /// Start a long-lived background process (`LongLivedProcessMixin::start_process`).
    async fn start_process(&self, command: &str, cwd: Option<&str>) -> SandboxResult<String>;

    /// Poll output and status of a long-lived background process.
    async fn poll_process(&self, process_id: &str) -> SandboxResult<ProcessStatus>;

    /// Write data to a running long-lived process's stdin.
    async fn write_stdin(&self, process_id: &str, data: &str) -> SandboxResult<()>;

    /// Terminate a long-lived process.
    async fn kill_process(&self, process_id: &str) -> SandboxResult<()>;

    /// Release backend resources (stop/remove container, close SSH session, stop processes).
    async fn cleanup(&self) -> SandboxResult<()>;
}

// =============================================================================
// Shared LongLivedProcessManager for local/host-backed processes
// =============================================================================

struct ManagedProcess {
    command: String,
    child: tokio::sync::Mutex<Child>,
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    output_buf: Arc<Mutex<String>>,
    exit_code: Arc<Mutex<Option<i32>>>,
}

/// Tracks long-lived background child processes with async stdout/stderr draining.
#[derive(Default)]
pub struct LongLivedProcessManager {
    procs: Mutex<HashMap<String, Arc<ManagedProcess>>>,
}

impl LongLivedProcessManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, command: String, mut child: Child) -> String {
        let id = format!("proc_{}", &Uuid::new_v4().simple().to_string()[..8]);
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let output_buf = Arc::new(Mutex::new(String::new()));

        if let Some(mut out) = stdout {
            let buf = output_buf.clone();
            tokio::spawn(async move {
                let mut tmp = [0u8; 4096];
                while let Ok(n) = out.read(&mut tmp).await {
                    if n == 0 {
                        break;
                    }
                    buf.lock().push_str(&String::from_utf8_lossy(&tmp[..n]));
                }
            });
        }
        if let Some(mut err) = stderr {
            let buf = output_buf.clone();
            tokio::spawn(async move {
                let mut tmp = [0u8; 4096];
                while let Ok(n) = err.read(&mut tmp).await {
                    if n == 0 {
                        break;
                    }
                    buf.lock().push_str(&String::from_utf8_lossy(&tmp[..n]));
                }
            });
        }

        let managed = Arc::new(ManagedProcess {
            command,
            child: tokio::sync::Mutex::new(child),
            stdin: tokio::sync::Mutex::new(stdin),
            output_buf,
            exit_code: Arc::new(Mutex::new(None)),
        });
        self.procs.lock().insert(id.clone(), managed);
        id
    }

    pub async fn poll(&self, id: &str) -> SandboxResult<ProcessStatus> {
        let proc = self
            .procs
            .lock()
            .get(id)
            .cloned()
            .ok_or_else(|| SandboxError::Process(format!("unknown process id '{id}'")))?;

        let mut exit_code = *proc.exit_code.lock();
        if exit_code.is_none() {
            let mut child = proc.child.lock().await;
            if let Ok(Some(status)) = child.try_wait() {
                let code = status.code().unwrap_or(-1);
                *proc.exit_code.lock() = Some(code);
                exit_code = Some(code);
            }
        }

        let output = proc.output_buf.lock().clone();
        Ok(ProcessStatus {
            id: id.to_owned(),
            command: proc.command.clone(),
            running: exit_code.is_none(),
            exit_code,
            output,
        })
    }

    pub async fn write_stdin(&self, id: &str, data: &str) -> SandboxResult<()> {
        let proc = self
            .procs
            .lock()
            .get(id)
            .cloned()
            .ok_or_else(|| SandboxError::Process(format!("unknown process id '{id}'")))?;

        let mut guard = proc.stdin.lock().await;
        let stdin = guard
            .as_mut()
            .ok_or_else(|| SandboxError::Process(format!("stdin closed for process '{id}'")))?;
        stdin.write_all(data.as_bytes()).await?;
        stdin.flush().await?;
        Ok(())
    }

    pub async fn kill(&self, id: &str) -> SandboxResult<()> {
        let proc = self
            .procs
            .lock()
            .get(id)
            .cloned()
            .ok_or_else(|| SandboxError::Process(format!("unknown process id '{id}'")))?;
        let mut child = proc.child.lock().await;
        let _ = child.kill().await;
        *proc.exit_code.lock() = Some(EXIT_CODE_INTERRUPTED);
        Ok(())
    }

    pub async fn kill_all(&self) {
        let all: Vec<Arc<ManagedProcess>> = self.procs.lock().drain().map(|(_, p)| p).collect();
        for proc in all {
            let mut child = proc.child.lock().await;
            let _ = child.kill().await;
        }
    }
}

/// Build a `reqwest::Client` that automatically bypasses system proxies for loopback URLs
/// (`127.0.0.1`, `localhost`, `[::1]`) so local gateways and `wiremock` tests work reliably.
pub(crate) fn build_sandbox_http_client(
    base_url: Option<&str>,
    timeout: Option<Duration>,
) -> SandboxResult<reqwest::Client> {
    let mut builder = reqwest::Client::builder().use_rustls_tls();
    if base_url.is_some_and(is_loopback_url) {
        builder = builder.no_proxy();
    }
    if let Some(t) = timeout {
        builder = builder.timeout(t);
    }
    builder.build().map_err(SandboxError::Network)
}

fn is_loopback_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http://127.0.0.1")
        || lower.starts_with("https://127.0.0.1")
        || lower.starts_with("http://localhost")
        || lower.starts_with("https://localhost")
        || lower.starts_with("http://[::1]")
        || lower.starts_with("https://[::1]")
}

/// POSIX single-quote shell escaping helper.
pub fn shell_quote_posix(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Resolve a path relative to a base directory.
pub(crate) fn resolve_local_path(cwd: &str, remote_path: &str) -> PathBuf {
    let p = PathBuf::from(remote_path);
    if p.is_absolute() {
        p
    } else {
        PathBuf::from(cwd).join(p)
    }
}
