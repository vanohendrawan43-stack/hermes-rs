//! Vercel Sandbox execution backend (`terminal_backends/vercel_sandbox.py`).
//! Supports `node24`, `node22`, `python3.13` runtimes, default CWD `/vercel/sandbox`,
//! transient HTTP retry (`408/425/429/5xx`), and bearer auth (`VERCEL_TOKEN`).

use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    ExecOutput, ExecRequest, ProcessStatus, SandboxError, SandboxResult, TerminalBackend,
    build_sandbox_http_client, shell_quote_posix,
};

pub const DEFAULT_VERCEL_API_URL: &str = "https://api.vercel.com";
pub const DEFAULT_VERCEL_CWD: &str = "/vercel/sandbox";

#[derive(Debug, Clone)]
pub struct VercelSandboxConfig {
    pub api_url: String,
    pub token: String,
    pub project_id: String,
    pub team_id: Option<String>,
    pub runtime: String,
    pub cwd: String,
}

impl VercelSandboxConfig {
    pub fn new(token: impl Into<String>, project_id: impl Into<String>) -> Self {
        Self {
            api_url: DEFAULT_VERCEL_API_URL.to_string(),
            token: token.into(),
            project_id: project_id.into(),
            team_id: None,
            runtime: "python3.13".to_string(),
            cwd: DEFAULT_VERCEL_CWD.to_string(),
        }
    }
}

/// Vercel Sandbox cloud execution backend.
pub struct VercelSandboxBackend {
    config: VercelSandboxConfig,
    client: reqwest::Client,
    sandbox_id: tokio::sync::Mutex<Option<String>>,
    cwd: Mutex<String>,
}

impl VercelSandboxBackend {
    pub fn new(config: VercelSandboxConfig) -> SandboxResult<Self> {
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
        let url = format!("{base}/v1/sandboxes");
        let body = json!({
            "projectId": self.config.project_id,
            "runtime": self.config.runtime,
        });

        for attempt in 1..=3u32 {
            let mut req = self
                .client
                .post(&url)
                .bearer_auth(&self.config.token)
                .json(&body);
            if let Some(ref team) = self.config.team_id {
                req = req.query(&[("teamId", team.as_str())]);
            }
            let resp = req.send().await?;
            let code = resp.status().as_u16();
            if resp.status().is_success() {
                let payload: Value = resp.json().await?;
                let id = payload
                    .get("sandbox")
                    .and_then(|s| s.get("id"))
                    .or_else(|| payload.get("id"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        SandboxError::Config("Vercel response missing sandbox id".to_string())
                    })?
                    .to_owned();
                *guard = Some(id.clone());
                return Ok(id);
            }
            let text = resp.text().await.unwrap_or_default();
            if attempt < 3 && matches!(code, 408 | 425 | 429 | 500 | 502 | 503 | 504) {
                tokio::time::sleep(Duration::from_millis(100 * u64::from(attempt))).await;
                continue;
            }
            return Err(SandboxError::Http {
                status: code,
                message: text,
            });
        }
        Err(SandboxError::Config(
            "Vercel sandbox creation exhausted retries".to_string(),
        ))
    }
}

#[async_trait]
impl TerminalBackend for VercelSandboxBackend {
    fn backend_name(&self) -> &str {
        "vercel_sandbox"
    }

    fn cwd(&self) -> String {
        self.cwd.lock().clone()
    }

    async fn execute(&self, request: ExecRequest) -> SandboxResult<ExecOutput> {
        let sid = self.ensure_sandbox().await?;
        let effective_cwd = request.cwd.unwrap_or_else(|| self.cwd.lock().clone());
        let base = self.config.api_url.trim_end_matches('/');
        let url = format!("{base}/v1/sandboxes/{sid}/cmd");
        let payload = json!({
            "command": "bash",
            "args": ["-c", request.command],
            "cwd": effective_cwd,
        });

        let mut req = self
            .client
            .post(&url)
            .bearer_auth(&self.config.token)
            .json(&payload);
        if let Some(ref team) = self.config.team_id {
            req = req.query(&[("teamId", team.as_str())]);
        }
        let resp = req.send().await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(SandboxError::Http {
                status: status.as_u16(),
                message: resp.text().await.unwrap_or_default(),
            });
        }
        let body: Value = resp.json().await?;
        let output = body
            .get("output")
            .or_else(|| body.get("stdout"))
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
        let url = format!("{base}/v1/sandboxes/{sid}/fs/read");
        let resp = self
            .client
            .get(&url)
            .bearer_auth(&self.config.token)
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
            "/tmp/hermes_vercel_{}.pid",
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
            "Vercel Sandbox detached process does not support interactive stdin".to_string(),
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
            let url = format!("{base}/v1/sandboxes/{id}/stop");
            let _ = self
                .client
                .post(&url)
                .bearer_auth(&self.config.token)
                .send()
                .await;
        }
        Ok(())
    }
}
