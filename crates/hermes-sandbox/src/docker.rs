//! Docker container sandbox (`terminal_backends/docker.py`) using `bollard`
//! with mount guards, egress network controls, and orphan container reaping.

use std::collections::HashMap;

use async_trait::async_trait;
use base64::Engine;
use bollard::Docker;
use bollard::container::{
    Config as ContainerConfig, CreateContainerOptions, ListContainersOptions,
    RemoveContainerOptions, StartContainerOptions,
};
use bollard::exec::{CreateExecOptions, StartExecResults};
use bollard::models::HostConfig;
use futures::StreamExt;
use parking_lot::Mutex;
use uuid::Uuid;

use crate::{
    EXIT_CODE_INTERRUPTED, EXIT_CODE_TIMEOUT, ExecOutput, ExecRequest, ProcessStatus, SandboxError,
    SandboxResult, TerminalBackend, shell_quote_posix,
};

/// Host paths refused by the Docker mount guard unless explicitly overridden.
const BLOCKED_MOUNT_PREFIXES: &[&str] = &[
    "/etc",
    "/root",
    "/var/run/docker.sock",
    "/.ssh",
    "/.aws",
    "c:\\windows",
    "c:/windows",
];

/// Validate a Docker bind mount specification (`host:container[:opts]`) against
/// sensitive host paths and credential files (`terminal_backends/docker.py`).
pub fn validate_docker_mount(spec: &str) -> SandboxResult<()> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(SandboxError::PolicyRefused("empty bind mount".to_string()));
    }
    // Extract host path (handling Windows drive letter like `C:\foo:/work`).
    let host_part = if trimmed.len() >= 2
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[1] == b':'
    {
        trimmed
            .get(2..)
            .and_then(|rest| rest.find(':').map(|pos| &trimmed[..pos + 2]))
            .unwrap_or(trimmed)
    } else {
        trimmed.split(':').next().unwrap_or(trimmed)
    };
    let normalized = host_part.trim().replace('\\', "/").to_ascii_lowercase();
    if normalized == "/" || normalized == "c:" || normalized == "c:/" {
        return Err(SandboxError::PolicyRefused(format!(
            "refusing to bind-mount root filesystem: {spec}"
        )));
    }
    if normalized.ends_with("/.env")
        || normalized.contains("/.ssh")
        || normalized.contains("/.aws")
        || normalized.contains("docker.sock")
    {
        return Err(SandboxError::PolicyRefused(format!(
            "refusing to bind-mount sensitive credential/socket path: {spec}"
        )));
    }
    for prefix in BLOCKED_MOUNT_PREFIXES {
        let p = prefix.replace('\\', "/");
        if normalized == p || normalized.starts_with(&format!("{p}/")) {
            return Err(SandboxError::PolicyRefused(format!(
                "refusing to bind-mount protected host path: {spec}"
            )));
        }
    }
    Ok(())
}

/// Configuration for `DockerBackend`.
#[derive(Debug, Clone)]
pub struct DockerSandboxConfig {
    pub image: String,
    pub task_id: String,
    pub cwd: String,
    pub mounts: Vec<String>,
    /// Network mode (`"none"`, `"bridge"`, or custom egress network name).
    pub network_mode: Option<String>,
    pub memory_limit_bytes: Option<i64>,
}

impl Default for DockerSandboxConfig {
    fn default() -> Self {
        Self {
            image: "ubuntu:24.04".to_string(),
            task_id: "default".to_string(),
            cwd: "/workspace".to_string(),
            mounts: Vec::new(),
            network_mode: None,
            memory_limit_bytes: None,
        }
    }
}

/// Docker container sandbox powered by `bollard`.
pub struct DockerBackend {
    config: DockerSandboxConfig,
    docker: Docker,
    container_id: Mutex<Option<String>>,
    cwd: Mutex<String>,
}

impl DockerBackend {
    pub fn new(config: DockerSandboxConfig) -> SandboxResult<Self> {
        for m in &config.mounts {
            validate_docker_mount(m)?;
        }
        let docker =
            Docker::connect_with_local_defaults().map_err(|e| SandboxError::Connection {
                reason: format!("failed to connect to Docker daemon: {e}"),
                retry_hint: "Ensure Docker Desktop or dockerd is running.".to_string(),
            })?;
        let cwd = config.cwd.clone();
        Ok(Self {
            config,
            docker,
            container_id: Mutex::new(None),
            cwd: Mutex::new(cwd),
        })
    }

    async fn ensure_container(&self) -> SandboxResult<String> {
        if let Some(id) = self.container_id.lock().clone() {
            return Ok(id);
        }

        let name = format!(
            "hermes-{}-{}",
            self.config.task_id,
            &Uuid::new_v4().simple().to_string()[..8]
        );
        let mut labels = HashMap::new();
        labels.insert("hermes.managed".to_string(), "true".to_string());
        labels.insert("hermes.task_id".to_string(), self.config.task_id.clone());

        let host_config = HostConfig {
            binds: if self.config.mounts.is_empty() {
                None
            } else {
                Some(self.config.mounts.clone())
            },
            network_mode: self.config.network_mode.clone(),
            memory: self.config.memory_limit_bytes,
            ..Default::default()
        };

        let container_cfg = ContainerConfig {
            image: Some(self.config.image.clone()),
            cmd: Some(vec!["sleep".to_string(), "infinity".to_string()]),
            working_dir: Some(self.config.cwd.clone()),
            labels: Some(labels),
            host_config: Some(host_config),
            ..Default::default()
        };

        let created = self
            .docker
            .create_container(
                Some(CreateContainerOptions {
                    name: name.as_str(),
                    platform: None,
                }),
                container_cfg,
            )
            .await
            .map_err(|e| SandboxError::Connection {
                reason: format!("docker create_container failed: {e}"),
                retry_hint: "Verify the Docker image exists and Docker daemon is reachable."
                    .to_string(),
            })?;

        self.docker
            .start_container(&created.id, None::<StartContainerOptions<String>>)
            .await
            .map_err(|e| SandboxError::Connection {
                reason: format!("docker start_container failed: {e}"),
                retry_hint: "Check container startup logs.".to_string(),
            })?;

        *self.container_id.lock() = Some(created.id.clone());
        Ok(created.id)
    }

    /// Remove all exited/orphaned containers carrying `hermes.managed=true`.
    pub async fn reap_orphans(&self) -> SandboxResult<usize> {
        let mut filters = HashMap::new();
        filters.insert("label".to_string(), vec!["hermes.managed=true".to_string()]);
        filters.insert("status".to_string(), vec!["exited".to_string()]);

        let list = self
            .docker
            .list_containers(Some(ListContainersOptions {
                all: true,
                filters,
                ..Default::default()
            }))
            .await
            .map_err(|e| SandboxError::Connection {
                reason: format!("docker list_containers failed: {e}"),
                retry_hint: "Ensure Docker daemon is running.".to_string(),
            })?;

        let mut reaped = 0usize;
        for c in list {
            if let Some(id) = c.id {
                let _ = self
                    .docker
                    .remove_container(
                        &id,
                        Some(RemoveContainerOptions {
                            force: true,
                            ..Default::default()
                        }),
                    )
                    .await;
                reaped += 1;
            }
        }
        Ok(reaped)
    }
}

#[async_trait]
impl TerminalBackend for DockerBackend {
    fn backend_name(&self) -> &str {
        "docker"
    }

    fn cwd(&self) -> String {
        self.cwd.lock().clone()
    }

    async fn execute(&self, request: ExecRequest) -> SandboxResult<ExecOutput> {
        let cid = self.ensure_container().await?;
        let effective_cwd = request.cwd.unwrap_or_else(|| self.cwd.lock().clone());
        let marker = format!(
            "__HERMES_CWD_{}__:",
            &Uuid::new_v4().simple().to_string()[..12]
        );

        let script = format!(
            "cd {} && {}\n__ec=$?\nprintf '\\n{marker}%s\\n' \"$PWD\"\nexit $__ec",
            shell_quote_posix(&effective_cwd),
            request.command
        );
        let env_vec: Vec<String> = request
            .env
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();

        let exec = self
            .docker
            .create_exec(
                &cid,
                CreateExecOptions {
                    attach_stdout: Some(true),
                    attach_stderr: Some(true),
                    cmd: Some(vec!["bash".to_string(), "-c".to_string(), script]),
                    env: if env_vec.is_empty() {
                        None
                    } else {
                        Some(env_vec)
                    },
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| SandboxError::Connection {
                reason: format!("docker create_exec failed: {e}"),
                retry_hint: "Verify container is still running.".to_string(),
            })?;

        let run_fut =
            async {
                let mut combined = String::new();
                if let StartExecResults::Attached { mut output, .. } =
                    self.docker.start_exec(&exec.id, None).await.map_err(|e| {
                        SandboxError::Process(format!("docker start_exec failed: {e}"))
                    })?
                {
                    while let Some(chunk) = output.next().await {
                        if let Ok(log) = chunk {
                            combined.push_str(&log.to_string());
                        }
                    }
                }
                let inspect = self.docker.inspect_exec(&exec.id).await.map_err(|e| {
                    SandboxError::Process(format!("docker inspect_exec failed: {e}"))
                })?;
                Ok::<(String, i32), SandboxError>((combined, inspect.exit_code.unwrap_or(0) as i32))
            };

        let res = tokio::select! {
            _ = request.cancel.cancelled() => {
                return Ok(ExecOutput {
                    output: "[Command interrupted]".to_string(),
                    returncode: EXIT_CODE_INTERRUPTED,
                    timed_out: false,
                    interrupted: true,
                    cwd: Some(effective_cwd),
                });
            }
            r = tokio::time::timeout(request.timeout, run_fut) => r,
        };

        let Ok(exec_res) = res else {
            return Ok(ExecOutput {
                output: format!("[Command timed out after {}s]", request.timeout.as_secs()),
                returncode: EXIT_CODE_TIMEOUT,
                timed_out: true,
                interrupted: false,
                cwd: Some(effective_cwd),
            });
        };

        let (raw, code) = exec_res?;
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
            "/tmp/hermes_proc_{}.pid",
            &Uuid::new_v4().simple().to_string()[..8]
        );
        let log_file = format!("{pid_file}.log");
        let launch = format!(
            "nohup bash -c {} > {} 2>&1 < /dev/null & echo $! > {}",
            shell_quote_posix(command),
            shell_quote_posix(&log_file),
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
            "detached container process does not support interactive stdin".to_string(),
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
        let cid = self.container_id.lock().take();
        if let Some(id) = cid {
            let _ = self
                .docker
                .remove_container(
                    &id,
                    Some(RemoveContainerOptions {
                        force: true,
                        ..Default::default()
                    }),
                )
                .await;
        }
        Ok(())
    }
}
