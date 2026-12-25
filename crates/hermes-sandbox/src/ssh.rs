//! Pure-Rust SSH terminal backend (`terminal_backends/ssh.py`) built on `russh`
//! (zero dependency on external `ssh` / `openssh` binaries on Windows).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine;
use parking_lot::Mutex;
use russh::ChannelMsg;
use russh::client;
use russh::keys::{PrivateKeyWithHashAlg, load_secret_key};
use uuid::Uuid;

use crate::{
    EXIT_CODE_INTERRUPTED, EXIT_CODE_TIMEOUT, ExecOutput, ExecRequest, ProcessStatus, SandboxError,
    SandboxResult, TerminalBackend, shell_quote_posix,
};

/// Configuration for `SshBackend`.
#[derive(Debug, Clone)]
pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub key_path: Option<PathBuf>,
    pub password: Option<String>,
    pub initial_cwd: String,
    pub env_passthrough: BTreeMap<String, String>,
}

impl SshConfig {
    pub fn new(host: impl Into<String>, user: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            port: 22,
            user: user.into(),
            key_path: None,
            password: None,
            initial_cwd: "~".to_string(),
            env_passthrough: BTreeMap::new(),
        }
    }
}

struct SshClientHandler;

impl client::Handler for SshClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _server_public_key: &russh::keys::PublicKey,
    ) -> std::result::Result<bool, Self::Error> {
        Ok(true)
    }
}

/// Pure-Rust SSH backend using `russh`.
pub struct SshBackend {
    config: SshConfig,
    cwd: Mutex<String>,
    session: tokio::sync::Mutex<Option<client::Handle<SshClientHandler>>>,
}

impl SshBackend {
    pub fn new(config: SshConfig) -> Self {
        let cwd = config.initial_cwd.clone();
        Self {
            config,
            cwd: Mutex::new(cwd),
            session: tokio::sync::Mutex::new(None),
        }
    }

    pub fn config(&self) -> &SshConfig {
        &self.config
    }

    /// Build the remote shell command with env passthrough and CWD marker.
    pub fn format_remote_command(
        &self,
        command: &str,
        cwd: &str,
        extra_env: &BTreeMap<String, String>,
        marker: &str,
    ) -> String {
        let mut exports = String::new();
        for (k, v) in self.config.env_passthrough.iter().chain(extra_env.iter()) {
            if k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                exports.push_str(&format!("export {k}={}; ", shell_quote_posix(v)));
            }
        }
        let cd_part = if cwd == "~" {
            "cd ~".to_string()
        } else {
            format!("cd {}", shell_quote_posix(cwd))
        };
        format!(
            "{exports}{cd_part} && {command}\n__ec=$?\nprintf '\\n{marker}%s\\n' \"$PWD\"\nexit $__ec"
        )
    }

    async fn ensure_connected(&self) -> SandboxResult<()> {
        let mut guard = self.session.lock().await;
        if guard.is_some() {
            return Ok(());
        }
        let russh_cfg = Arc::new(client::Config::default());
        let addr = (self.config.host.as_str(), self.config.port);
        let mut handle = client::connect(russh_cfg, addr, SshClientHandler)
            .await
            .map_err(|e| SandboxError::Connection {
                reason: format!(
                    "SSH connect to {}:{} failed: {e}",
                    self.config.host, self.config.port
                ),
                retry_hint: "Verify SSH host, port, and network connectivity.".to_string(),
            })?;

        let authed = if let Some(ref key_path) = self.config.key_path {
            let key = load_secret_key(key_path, None).map_err(|e| {
                SandboxError::Config(format!(
                    "failed to load SSH key {}: {e}",
                    key_path.display()
                ))
            })?;
            handle
                .authenticate_publickey(
                    &self.config.user,
                    PrivateKeyWithHashAlg::new(Arc::new(key), None),
                )
                .await
                .map_err(|e| SandboxError::Connection {
                    reason: format!("SSH publickey auth failed: {e}"),
                    retry_hint: "Verify SSH key and remote authorized_keys.".to_string(),
                })?
                .success()
        } else if let Some(ref pw) = self.config.password {
            handle
                .authenticate_password(&self.config.user, pw)
                .await
                .map_err(|e| SandboxError::Connection {
                    reason: format!("SSH password auth failed: {e}"),
                    retry_hint: "Verify SSH username/password.".to_string(),
                })?
                .success()
        } else {
            return Err(SandboxError::Config(
                "SSH backend requires either key_path or password".to_string(),
            ));
        };

        if !authed {
            return Err(SandboxError::Connection {
                reason: "SSH authentication rejected by server".to_string(),
                retry_hint: "Check SSH credentials.".to_string(),
            });
        }

        *guard = Some(handle);
        Ok(())
    }
}

#[async_trait]
impl TerminalBackend for SshBackend {
    fn backend_name(&self) -> &str {
        "ssh"
    }

    fn cwd(&self) -> String {
        self.cwd.lock().clone()
    }

    async fn execute(&self, request: ExecRequest) -> SandboxResult<ExecOutput> {
        self.ensure_connected().await?;
        let effective_cwd = request.cwd.unwrap_or_else(|| self.cwd.lock().clone());
        let marker = format!(
            "__HERMES_CWD_{}__:",
            &Uuid::new_v4().simple().to_string()[..12]
        );
        let script =
            self.format_remote_command(&request.command, &effective_cwd, &request.env, &marker);

        let mut channel = {
            let guard = self.session.lock().await;
            let handle = guard.as_ref().ok_or_else(|| SandboxError::Connection {
                reason: "SSH session not connected".to_string(),
                retry_hint: "Retry command.".to_string(),
            })?;
            handle
                .channel_open_session()
                .await
                .map_err(|e| SandboxError::Connection {
                    reason: format!("SSH channel_open_session failed: {e}"),
                    retry_hint: "Retry command.".to_string(),
                })?
        };

        channel
            .exec(true, script)
            .await
            .map_err(|e| SandboxError::Process(format!("SSH exec failed: {e}")))?;

        let read_fut = async {
            let mut output = String::new();
            let mut code = 0i32;
            while let Some(msg) = channel.wait().await {
                match msg {
                    ChannelMsg::Data { data } => {
                        output.push_str(&String::from_utf8_lossy(&data));
                    }
                    ChannelMsg::ExtendedData { data, .. } => {
                        output.push_str(&String::from_utf8_lossy(&data));
                    }
                    ChannelMsg::ExitStatus { exit_status } => {
                        code = exit_status as i32;
                    }
                    ChannelMsg::Eof | ChannelMsg::Close => break,
                    _ => {}
                }
            }
            (output, code)
        };

        let res = tokio::select! {
            _ = request.cancel.cancelled() => {
                let _ = channel.close().await;
                return Ok(ExecOutput {
                    output: "[Command interrupted]".to_string(),
                    returncode: EXIT_CODE_INTERRUPTED,
                    timed_out: false,
                    interrupted: true,
                    cwd: Some(effective_cwd),
                });
            }
            r = tokio::time::timeout(request.timeout, read_fut) => r,
        };

        let Ok((raw, code)) = res else {
            let _ = channel.close().await;
            return Ok(ExecOutput {
                output: format!("[Command timed out after {}s]", request.timeout.as_secs()),
                returncode: EXIT_CODE_TIMEOUT,
                timed_out: true,
                interrupted: false,
                cwd: Some(effective_cwd),
            });
        };

        let mut new_cwd = None;
        let mut lines = Vec::new();
        for l in raw.lines() {
            if let Some(rest) = l.strip_prefix(&marker) {
                new_cwd = Some(rest.trim().to_owned());
            } else {
                lines.push(l);
            }
        }
        if let Some(ref updated) = new_cwd {
            *self.cwd.lock() = updated.clone();
        }

        Ok(ExecOutput {
            output: lines.join("\n"),
            returncode: code,
            timed_out: false,
            interrupted: false,
            cwd: new_cwd.or(Some(effective_cwd)),
        })
    }

    async fn fetch_file(&self, remote_path: &str) -> SandboxResult<Vec<u8>> {
        let cmd = format!("base64 -w0 {}", shell_quote_posix(remote_path));
        let out = self.execute(ExecRequest::new(cmd)).await?;
        if out.returncode != 0 {
            return Err(SandboxError::FileFetch(out.output));
        }
        base64::engine::general_purpose::STANDARD
            .decode(out.output.trim())
            .map_err(|e| SandboxError::FileFetch(format!("base64 decode error: {e}")))
    }

    async fn fetch_realpath(&self, remote_path: &str) -> SandboxResult<String> {
        let cmd = format!("realpath {}", shell_quote_posix(remote_path));
        let out = self.execute(ExecRequest::new(cmd)).await?;
        if out.returncode != 0 {
            return Err(SandboxError::FileFetch(out.output));
        }
        Ok(out.output.trim().to_owned())
    }

    async fn start_process(&self, command: &str, cwd: Option<&str>) -> SandboxResult<String> {
        let pid_file = format!(
            "/tmp/hermes_ssh_{}.pid",
            &Uuid::new_v4().simple().to_string()[..8]
        );
        let launch = format!(
            "nohup bash -c {} > {}.log 2>&1 < /dev/null & echo $! > {}",
            shell_quote_posix(command),
            shell_quote_posix(&pid_file),
            shell_quote_posix(&pid_file)
        );
        let mut req = ExecRequest::new(launch);
        req.cwd = cwd.map(ToOwned::to_owned);
        self.execute(req).await?;
        Ok(pid_file)
    }

    async fn poll_process(&self, process_id: &str) -> SandboxResult<ProcessStatus> {
        let cmd = format!(
            "pid=$(cat {p} 2>/dev/null || true); if [ -n \"$pid\" ] && kill -0 \"$pid\" 2>/dev/null; then echo RUNNING; else echo STOPPED; fi; cat {p}.log 2>/dev/null || true",
            p = shell_quote_posix(process_id)
        );
        let out = self.execute(ExecRequest::new(cmd)).await?;
        let mut lines = out.output.lines();
        let running = lines.next().is_some_and(|l| l.trim() == "RUNNING");
        let body = lines.collect::<Vec<_>>().join("\n");
        Ok(ProcessStatus {
            id: process_id.to_owned(),
            command: String::new(),
            running,
            exit_code: if running { None } else { Some(0) },
            output: body,
        })
    }

    async fn write_stdin(&self, _process_id: &str, _data: &str) -> SandboxResult<()> {
        Err(SandboxError::Process(
            "detached SSH process does not support interactive stdin".to_string(),
        ))
    }

    async fn kill_process(&self, process_id: &str) -> SandboxResult<()> {
        let cmd = format!(
            "pid=$(cat {p} 2>/dev/null || true); [ -n \"$pid\" ] && kill -9 \"$pid\" 2>/dev/null || true",
            p = shell_quote_posix(process_id)
        );
        let _ = self.execute(ExecRequest::new(cmd)).await;
        Ok(())
    }

    async fn cleanup(&self) -> SandboxResult<()> {
        let mut guard = self.session.lock().await;
        if let Some(handle) = guard.take() {
            let _ = handle
                .disconnect(russh::Disconnect::ByApplication, "", "en")
                .await;
        }
        Ok(())
    }
}
