//! Gateway local control IPC mirrored 1:1 from
//! `./reference/hermes-agent/gateway/control_socket.py`.
//!
//! - Wire contract: ONE request per connection — one JSON line in, one JSON line out, then close.
//! - Windows: native named pipe `\\.\pipe\hermes-gateway-<16hex>` via `tokio::net::windows::named_pipe`.
//! - POSIX: Unix domain socket `$HERMES_HOME/gateway.sock` via `tokio::net::UnixListener`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub const CONTROL_PROTOCOL_VERSION: u32 = 1;
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;

/// Deterministic 16-char hex hash of `home` used for Windows named pipe and fallback socket names.
pub fn home_hash(home: &Path) -> String {
    let raw = home.to_string_lossy().to_ascii_lowercase();
    let digest = Sha256::digest(raw.as_bytes());
    hex::encode(digest)[..16].to_string()
}

/// Per-HERMES_HOME Windows named pipe path (`\\.\pipe\hermes-gateway-<16hex>`).
pub fn windows_pipe_name(home: &Path) -> String {
    format!(r"\\.\pipe\hermes-gateway-{}", home_hash(home))
}

/// Per-HERMES_HOME POSIX Unix domain socket path (`$HERMES_HOME/gateway.sock`).
pub fn unix_socket_path(home: &Path) -> PathBuf {
    home.join("gateway.sock")
}

/// Callback handling a parsed single-line JSON control request and returning a JSON reply.
pub type ControlHandler = Arc<dyn Fn(Value) -> Value + Send + Sync + 'static>;

/// Default control request handler supporting `identify`, `status`, `resolve-profile`,
/// `session-ticket`, and `ping`.
pub fn default_control_handler(profile: String, served_profiles: Vec<String>) -> ControlHandler {
    let pid = std::process::id();
    let started_at = chrono::Utc::now().to_rfc3339();
    Arc::new(move |req: Value| {
        let verb = req
            .get("verb")
            .or_else(|| req.get("op"))
            .or_else(|| req.get("method"))
            .and_then(Value::as_str)
            .unwrap_or("");
        match verb {
            "identify" => json!({
                "ok": true,
                "protocol_version": CONTROL_PROTOCOL_VERSION,
                "pid": pid,
                "profile": profile,
                "served_profiles": served_profiles,
                "started_at": started_at,
                "version": env!("CARGO_PKG_VERSION"),
            }),
            "status" => json!({
                "ok": true,
                "running": true,
                "pid": pid,
                "profile": profile,
                "served_profiles": served_profiles,
            }),
            "resolve-profile" => {
                let target = req
                    .get("profile")
                    .and_then(Value::as_str)
                    .unwrap_or("default");
                let served = target == "default"
                    || target == profile
                    || served_profiles.iter().any(|p| p == target);
                json!({
                    "ok": true,
                    "profile": target,
                    "served": served,
                })
            }
            "session-ticket" => json!({
                "ok": true,
                "ticket": format!("tkt_{}", Uuid::new_v4().simple()),
            }),
            "ping" => json!({ "ok": true, "pong": true }),
            other => json!({
                "ok": false,
                "error": format!("unknown control verb: {other}"),
            }),
        }
    })
}

async fn handle_stream<S>(stream: S, handler: ControlHandler)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (reader, mut writer) = tokio::io::split(stream);
    let mut buf_reader = BufReader::new(reader);
    let mut line = String::new();
    if let Ok(n) = buf_reader.read_line(&mut line).await
        && n > 0
        && n <= MAX_REQUEST_BYTES
    {
        let reply = match serde_json::from_str::<Value>(line.trim()) {
            Ok(req) => (handler)(req),
            Err(e) => json!({ "ok": false, "error": format!("invalid json: {e}") }),
        };
        let mut out = reply.to_string();
        out.push('\n');
        let _ = writer.write_all(out.as_bytes()).await;
        let _ = writer.flush().await;
    }
}

/// Running local control IPC server (Windows Named Pipe or POSIX Unix Domain Socket).
pub struct ControlIpcServer {
    pub endpoint: String,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl ControlIpcServer {
    #[cfg(windows)]
    pub async fn start(home: &Path, handler: ControlHandler) -> Result<Self, String> {
        use tokio::net::windows::named_pipe::ServerOptions;

        let pipe_name = windows_pipe_name(home);
        // Create the first pipe instance synchronously before returning so clients can connect immediately.
        let mut server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&pipe_name)
            .map_err(|e| format!("failed to create named pipe '{pipe_name}': {e}"))?;

        let cancel = CancellationToken::new();
        let cancel_loop = cancel.clone();
        let pipe_loop = pipe_name.clone();

        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = cancel_loop.cancelled() => break,
                    res = server.connect() => {
                        if res.is_err() {
                            break;
                        }
                        let connected = server;
                        let next = ServerOptions::new().create(&pipe_loop);
                        let h = Arc::clone(&handler);
                        tokio::spawn(async move {
                            handle_stream(connected, h).await;
                        });
                        match next {
                            Ok(s) => server = s,
                            Err(_) => break,
                        }
                    }
                }
            }
        });

        Ok(Self {
            endpoint: pipe_name,
            cancel,
            task,
        })
    }

    #[cfg(unix)]
    pub async fn start(home: &Path, handler: ControlHandler) -> Result<Self, String> {
        use tokio::net::UnixListener;

        let sock_path = unix_socket_path(home);
        if let Some(parent) = sock_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path)
            .map_err(|e| format!("failed to bind unix socket '{}': {e}", sock_path.display()))?;

        let cancel = CancellationToken::new();
        let cancel_loop = cancel.clone();
        let endpoint = sock_path.display().to_string();

        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = cancel_loop.cancelled() => break,
                    res = listener.accept() => {
                        let Ok((stream, _)) = res else { break; };
                        let h = Arc::clone(&handler);
                        tokio::spawn(async move {
                            handle_stream(stream, h).await;
                        });
                    }
                }
            }
            let _ = std::fs::remove_file(&sock_path);
        });

        Ok(Self {
            endpoint,
            cancel,
            task,
        })
    }

    pub fn shutdown(self) {
        self.cancel.cancel();
        self.task.abort();
    }
}

/// Client for sending a single JSON-line control request to a running `ControlIpcServer`.
pub struct ControlIpcClient;

impl ControlIpcClient {
    #[cfg(windows)]
    pub async fn request(home: &Path, payload: &Value) -> Result<Value, String> {
        use tokio::net::windows::named_pipe::ClientOptions;

        let pipe_name = windows_pipe_name(home);
        let mut client = None;
        for _ in 0..10 {
            match ClientOptions::new().open(&pipe_name) {
                Ok(c) => {
                    client = Some(c);
                    break;
                }
                Err(e) if e.raw_os_error() == Some(231) => {
                    // ERROR_PIPE_BUSY: wait briefly for next instance.
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                Err(e) => return Err(format!("failed to open named pipe '{pipe_name}': {e}")),
            }
        }
        let stream = client.ok_or_else(|| format!("named pipe '{pipe_name}' busy"))?;
        Self::exchange(stream, payload).await
    }

    #[cfg(unix)]
    pub async fn request(home: &Path, payload: &Value) -> Result<Value, String> {
        use tokio::net::UnixStream;

        let sock_path = unix_socket_path(home);
        let stream = UnixStream::connect(&sock_path).await.map_err(|e| {
            format!(
                "failed to connect unix socket '{}': {e}",
                sock_path.display()
            )
        })?;
        Self::exchange(stream, payload).await
    }

    async fn exchange<S>(stream: S, payload: &Value) -> Result<Value, String>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let (reader, mut writer) = tokio::io::split(stream);
        let mut line = payload.to_string();
        line.push('\n');
        writer
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("IPC write failed: {e}"))?;
        writer
            .flush()
            .await
            .map_err(|e| format!("IPC flush failed: {e}"))?;

        let mut buf_reader = BufReader::new(reader);
        let mut resp = String::new();
        buf_reader
            .read_line(&mut resp)
            .await
            .map_err(|e| format!("IPC read failed: {e}"))?;
        serde_json::from_str::<Value>(resp.trim())
            .map_err(|e| format!("IPC invalid JSON response: {e}"))
    }
}
