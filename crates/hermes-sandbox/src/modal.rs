//! Modal cloud sandbox (`terminal_backends/modal.py` & `managed_modal.py`).
//! Supports both:
//! - **Managed Modal** via Nous Tool Gateway (`/v1/sandboxes`, `/v1/sandboxes/{id}/execs`, poll, cancel)
//! - **Direct Modal** via Modal REST API (`MODAL_TOKEN_ID` / `MODAL_TOKEN_SECRET`)

use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use parking_lot::Mutex;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    EXIT_CODE_INTERRUPTED, ExecOutput, ExecRequest, ProcessStatus, SandboxError, SandboxResult,
    TerminalBackend, build_sandbox_http_client, shell_quote_posix,
};

#[derive(Debug, Clone)]
pub enum ModalAuth {
    /// Managed mode via Nous Tool Gateway (`TERMINAL_MODAL_MODE=managed`).
    ManagedGateway {
        gateway_origin: String,
        nous_user_token: String,
    },
    /// Direct Modal REST API (`MODAL_TOKEN_ID` + `MODAL_TOKEN_SECRET`).
    Direct {
        endpoint: String,
        token_id: String,
        token_secret: String,
    },
}

#[derive(Debug, Clone)]
pub struct ModalConfig {
    pub auth: ModalAuth,
    pub image: String,
    pub cwd: String,
    pub task_id: String,
    pub persistent_filesystem: bool,
}

/// Modal cloud sandbox backend (managed gateway + direct REST).
pub struct ModalBackend {
    config: ModalConfig,
    client: reqwest::Client,
    sandbox_id: tokio::sync::Mutex<Option<String>>,
    cwd: Mutex<String>,
}

impl ModalBackend {
    pub fn new(config: ModalConfig) -> SandboxResult<Self> {
        let base_url = match &config.auth {
            ModalAuth::ManagedGateway { gateway_origin, .. } => gateway_origin.as_str(),
            ModalAuth::Direct { endpoint, .. } => endpoint.as_str(),
        };
        let client = build_sandbox_http_client(Some(base_url), Some(Duration::from_secs(60)))?;
        let cwd = config.cwd.clone();
        Ok(Self {
            config,
            client,
            sandbox_id: tokio::sync::Mutex::new(None),
            cwd: Mutex::new(cwd),
        })
    }

    fn base_url(&self) -> &str {
        match &self.config.auth {
            ModalAuth::ManagedGateway { gateway_origin, .. } => {
                gateway_origin.trim_end_matches('/')
            }
            ModalAuth::Direct { endpoint, .. } => endpoint.trim_end_matches('/'),
        }
    }

    fn apply_auth(&self, builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.config.auth {
            ModalAuth::ManagedGateway {
                nous_user_token, ..
            } => builder.bearer_auth(nous_user_token),
            ModalAuth::Direct {
                token_id,
                token_secret,
                ..
            } => builder
                .header("Modal-Key", token_id)
                .header("Modal-Secret", token_secret),
        }
    }

    async fn ensure_sandbox(&self) -> SandboxResult<String> {
        let mut guard = self.sandbox_id.lock().await;
        if let Some(ref id) = *guard {
            return Ok(id.clone());
        }
        let url = format!("{}/v1/sandboxes", self.base_url());
        let body = json!({
            "image": self.config.image,
            "cwd": self.config.cwd,
            "taskId": self.config.task_id,
            "persistentFilesystem": self.config.persistent_filesystem,
        });
        let resp = self
            .apply_auth(self.client.post(&url).json(&body))
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(SandboxError::Http {
                status: status.as_u16(),
                message: resp.text().await.unwrap_or_default(),
            });
        }
        let payload: Value = resp.json().await?;
        let id = payload
            .get("sandboxId")
            .or_else(|| payload.get("id"))
            .and_then(Value::as_str)
            .ok_or_else(|| SandboxError::Config("Modal response missing sandboxId".to_string()))?
            .to_owned();
        *guard = Some(id.clone());
        Ok(id)
    }
}

#[async_trait]
impl TerminalBackend for ModalBackend {
    fn backend_name(&self) -> &str {
        "modal"
    }

    fn cwd(&self) -> String {
        self.cwd.lock().clone()
    }

    async fn execute(&self, request: ExecRequest) -> SandboxResult<ExecOutput> {
        let sid = self.ensure_sandbox().await?;
        let effective_cwd = request.cwd.unwrap_or_else(|| self.cwd.lock().clone());
        let exec_id = Uuid::new_v4().to_string();
        let url = format!("{}/v1/sandboxes/{sid}/execs", self.base_url());

        let mut payload = json!({
            "execId": exec_id,
            "command": request.command,
            "cwd": effective_cwd,
            "timeoutMs": request.timeout.as_millis() as u64,
        });
        if let Some(ref stdin_data) = request.stdin_data
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert("stdinData".to_string(), Value::String(stdin_data.clone()));
        }

        let resp = tokio::select! {
            _ = request.cancel.cancelled() => {
                return Ok(ExecOutput {
                    output: "[Command interrupted - Modal sandbox exec cancelled]".to_string(),
                    returncode: EXIT_CODE_INTERRUPTED,
                    timed_out: false,
                    interrupted: true,
                    cwd: Some(effective_cwd),
                });
            }
            r = self.apply_auth(self.client.post(&url).json(&payload)).send() => r?,
        };

        let status = resp.status();
        if !status.is_success() {
            return Err(SandboxError::Http {
                status: status.as_u16(),
                message: resp.text().await.unwrap_or_default(),
            });
        }

        let mut body: Value = resp.json().await?;
        loop {
            let state = body
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("completed");
            if matches!(state, "completed" | "failed" | "cancelled" | "timeout") {
                let output = body
                    .get("output")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let rc = body
                    .get("returncode")
                    .or_else(|| body.get("exitCode"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0) as i32;
                let new_cwd = body
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                if let Some(ref updated) = new_cwd {
                    *self.cwd.lock() = updated.clone();
                }
                return Ok(ExecOutput {
                    output,
                    returncode: rc,
                    timed_out: state == "timeout",
                    interrupted: state == "cancelled",
                    cwd: new_cwd.or(Some(effective_cwd)),
                });
            }

            if request.cancel.is_cancelled() {
                let cancel_url = format!(
                    "{}/v1/sandboxes/{sid}/execs/{exec_id}/cancel",
                    self.base_url()
                );
                let _ = self.apply_auth(self.client.post(&cancel_url)).send().await;
                return Ok(ExecOutput {
                    output: "[Command interrupted - Modal sandbox exec cancelled]".to_string(),
                    returncode: EXIT_CODE_INTERRUPTED,
                    timed_out: false,
                    interrupted: true,
                    cwd: Some(effective_cwd),
                });
            }

            tokio::time::sleep(Duration::from_millis(100)).await;
            let poll_url = format!("{}/v1/sandboxes/{sid}/execs/{exec_id}", self.base_url());
            let poll_resp = self.apply_auth(self.client.get(&poll_url)).send().await?;
            body = poll_resp.json().await?;
        }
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
            "/tmp/hermes_modal_{}.pid",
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
        Ok(ProcessStatus {
            id: process_id.to_owned(),
            command: String::new(),
            running,
            exit_code: if running { None } else { Some(0) },
            output: lines.collect::<Vec<_>>().join("\n"),
        })
    }

    async fn write_stdin(&self, _process_id: &str, _data: &str) -> SandboxResult<()> {
        Err(SandboxError::Process(
            "Modal detached process does not support interactive stdin".to_string(),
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
        let sid = self.sandbox_id.lock().await.take();
        if let Some(id) = sid {
            let url = format!("{}/v1/sandboxes/{id}", self.base_url());
            let _ = self.apply_auth(self.client.delete(&url)).send().await;
        }
        Ok(())
    }
}
