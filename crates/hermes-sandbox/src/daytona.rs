//! Daytona cloud sandbox (`terminal_backends/daytona.py`) native Rust REST client.
//! Enforces Daytona's 10 GiB disk cap, persistent stop/resume by `hermes-{task_id}`,
//! and `DAYTONA_API_KEY` bearer authentication.

use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    ExecOutput, ExecRequest, ProcessStatus, SandboxError, SandboxResult, TerminalBackend,
    build_sandbox_http_client, shell_quote_posix,
};

pub const DEFAULT_DAYTONA_API_URL: &str = "https://app.daytona.io/api";
pub const DAYTONA_MAX_DISK_GIB: u32 = 10;

#[derive(Debug, Clone)]
pub struct DaytonaConfig {
    pub api_url: String,
    pub api_key: String,
    pub image: String,
    pub task_id: String,
    pub cwd: String,
    pub cpu: u32,
    pub memory_gib: u32,
    pub disk_gib: u32,
    pub persistent_filesystem: bool,
}

impl DaytonaConfig {
    pub fn new(
        api_key: impl Into<String>,
        image: impl Into<String>,
        task_id: impl Into<String>,
    ) -> Self {
        Self {
            api_url: DEFAULT_DAYTONA_API_URL.to_string(),
            api_key: api_key.into(),
            image: image.into(),
            task_id: task_id.into(),
            cwd: "/home/daytona".to_string(),
            cpu: 1,
            memory_gib: 5,
            disk_gib: DAYTONA_MAX_DISK_GIB,
            persistent_filesystem: true,
        }
    }
}

/// Daytona cloud sandbox backend.
pub struct DaytonaBackend {
    config: DaytonaConfig,
    client: reqwest::Client,
    sandbox_id: tokio::sync::Mutex<Option<String>>,
    cwd: Mutex<String>,
}

impl DaytonaBackend {
    pub fn new(mut config: DaytonaConfig) -> SandboxResult<Self> {
        if config.disk_gib > DAYTONA_MAX_DISK_GIB {
            config.disk_gib = DAYTONA_MAX_DISK_GIB;
        }
        let client =
            build_sandbox_http_client(Some(&config.api_url), Some(Duration::from_secs(60)))?;
        let cwd = config.cwd.clone();
        Ok(Self {
            config,
            client,
            sandbox_id: tokio::sync::Mutex::new(None),
            cwd: Mutex::new(cwd),
        })
    }

    async fn ensure_sandbox(&self) -> SandboxResult<String> {
        let mut guard = self.sandbox_id.lock().await;
        if let Some(ref id) = *guard {
            return Ok(id.clone());
        }
        let base = self.config.api_url.trim_end_matches('/');
        let name = format!("hermes-{}", self.config.task_id);
        let url = format!("{base}/sandbox");
        let body = json!({
            "name": name,
            "image": self.config.image,
            "labels": { "hermes_task_id": self.config.task_id },
            "resources": {
                "cpu": self.config.cpu,
                "memory": self.config.memory_gib,
                "disk": self.config.disk_gib,
            }
        });
        let resp = self
            .client
            .post(&url)
            .bearer_auth(&self.config.api_key)
            .json(&body)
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
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| SandboxError::Config("Daytona response missing sandbox id".to_string()))?
            .to_owned();
        *guard = Some(id.clone());
        Ok(id)
    }
}

#[async_trait]
impl TerminalBackend for DaytonaBackend {
    fn backend_name(&self) -> &str {
        "daytona"
    }

    fn cwd(&self) -> String {
        self.cwd.lock().clone()
    }

    async fn execute(&self, request: ExecRequest) -> SandboxResult<ExecOutput> {
        let sid = self.ensure_sandbox().await?;
        let effective_cwd = request.cwd.unwrap_or_else(|| self.cwd.lock().clone());
        let base = self.config.api_url.trim_end_matches('/');
        let url = format!("{base}/toolbox/{sid}/process/execute");
        let payload = json!({
            "command": request.command,
            "cwd": effective_cwd,
            "timeout": request.timeout.as_secs(),
        });

        let resp = self
            .client
            .post(&url)
            .bearer_auth(&self.config.api_key)
            .json(&payload)
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(SandboxError::Http {
                status: status.as_u16(),
                message: resp.text().await.unwrap_or_default(),
            });
        }
        let body: Value = resp.json().await?;
        let output = body
            .get("result")
            .or_else(|| body.get("output"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let rc = body.get("exitCode").and_then(Value::as_i64).unwrap_or(0) as i32;
        Ok(ExecOutput {
            output,
            returncode: rc,
            timed_out: false,
            interrupted: false,
            cwd: Some(effective_cwd),
        })
    }

    async fn fetch_file(&self, remote_path: &str) -> SandboxResult<Vec<u8>> {
        let sid = self.ensure_sandbox().await?;
        let base = self.config.api_url.trim_end_matches('/');
        let url = format!("{base}/toolbox/{sid}/files/download");
        let resp = self
            .client
            .get(&url)
            .bearer_auth(&self.config.api_key)
            .query(&[("path", remote_path)])
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(SandboxError::FileFetch(
                resp.text().await.unwrap_or_default(),
            ));
        }
        Ok(resp.bytes().await?.to_vec())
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
            "/tmp/hermes_daytona_{}.pid",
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
            "Daytona detached process does not support interactive stdin".to_string(),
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
            let base = self.config.api_url.trim_end_matches('/');
            let action_url = if self.config.persistent_filesystem {
                format!("{base}/sandbox/{id}/stop")
            } else {
                format!("{base}/sandbox/{id}")
            };
            let req = if self.config.persistent_filesystem {
                self.client.post(&action_url)
            } else {
                self.client.delete(&action_url)
            };
            let _ = req.bearer_auth(&self.config.api_key).send().await;
        }
        Ok(())
    }
}
