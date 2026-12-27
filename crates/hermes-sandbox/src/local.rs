//! Native Windows + POSIX `LocalBackend` (`terminal_backends/local.py`).
//!
//! - Spawn-per-call execution with CWD persistence across calls via in-band CWD marker
//! - Session env snapshot persisted and applied on every invocation
//! - Timeout enforcement (exit code 124) & cancellation (exit code 130)
//! - Native host filesystem reads (`fetch_file`, `fetch_file_chunks`, `fetch_realpath`)
//! - `LongLivedProcessManager` for background processes

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Stdio;

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use uuid::Uuid;

use crate::{
    EXIT_CODE_INTERRUPTED, EXIT_CODE_TIMEOUT, ExecOutput, ExecRequest, LongLivedProcessManager,
    ProcessStatus, SandboxError, SandboxResult, TerminalBackend, resolve_local_path,
};

/// Native local host terminal backend (Windows PowerShell/cmd + POSIX bash).
pub struct LocalBackend {
    cwd: Mutex<String>,
    env_snapshot: Mutex<BTreeMap<String, String>>,
    processes: LongLivedProcessManager,
    os_sandbox_enabled: bool,
    os_limits: hermes_os::SandboxLimits,
}

impl LocalBackend {
    pub fn new(initial_cwd: impl Into<PathBuf>) -> Self {
        let cwd_path = initial_cwd.into();
        let cwd_str = cwd_path.to_string_lossy().into_owned();
        Self {
            cwd: Mutex::new(cwd_str),
            env_snapshot: Mutex::new(BTreeMap::new()),
            processes: LongLivedProcessManager::new(),
            os_sandbox_enabled: true,
            os_limits: hermes_os::SandboxLimits::default(),
        }
    }

    /// Configure Win32 Job Object / POSIX process-group sandbox limits (`extensions.os`).
    pub fn with_os_limits(mut self, enabled: bool, limits: hermes_os::SandboxLimits) -> Self {
        self.os_sandbox_enabled = enabled;
        self.os_limits = limits;
        self
    }

    /// Seed or update a persistent session environment variable.
    pub fn set_env(&self, key: impl Into<String>, value: impl Into<String>) {
        self.env_snapshot.lock().insert(key.into(), value.into());
    }

    fn build_wrapped_command(command: &str, marker: &str) -> (String, Vec<String>) {
        if cfg!(windows) {
            // Use Windows PowerShell so Unix-like & PowerShell commands (`cd`, `echo`, etc.) work cleanly
            // and emit the exact resulting working directory after the marker while preserving exit code.
            let script = format!(
                "{command}\n$__hermes_ec = if ($null -ne $LASTEXITCODE) {{ $LASTEXITCODE }} elseif ($?) {{ 0 }} else {{ 1 }}\nWrite-Output \"{marker}$((Get-Location).Path)\"\nexit $__hermes_ec"
            );
            (
                "powershell.exe".to_string(),
                vec![
                    "-NoProfile".to_string(),
                    "-NonInteractive".to_string(),
                    "-Command".to_string(),
                    script,
                ],
            )
        } else {
            let script = format!(
                "{command}\n__hermes_ec=$?\nprintf '\\n{marker}%s\\n' \"$PWD\"\nexit $__hermes_ec"
            );
            ("bash".to_string(), vec!["-c".to_string(), script])
        }
    }
}

#[async_trait]
impl TerminalBackend for LocalBackend {
    fn backend_name(&self) -> &str {
        "local"
    }

    fn is_local(&self) -> bool {
        true
    }

    fn uses_host_filesystem(&self) -> bool {
        true
    }

    fn cwd(&self) -> String {
        self.cwd.lock().clone()
    }

    async fn execute(&self, request: ExecRequest) -> SandboxResult<ExecOutput> {
        let effective_cwd = request.cwd.unwrap_or_else(|| self.cwd.lock().clone());
        let marker = format!(
            "__HERMES_CWD_{}__:",
            &Uuid::new_v4().simple().to_string()[..12]
        );
        let (bin, args) = Self::build_wrapped_command(&request.command, &marker);

        let mut cmd = Command::new(&bin);
        cmd.args(&args)
            .current_dir(&effective_cwd)
            .kill_on_drop(true)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(if request.stdin_data.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        // On Unix, isolate the child in its own process group (`pgid == child_pid`) so
        // `ProcessSandboxGuard::terminate()` targeting `-<child_pid>` never signals `hermes`.
        #[cfg(unix)]
        {
            cmd.process_group(0);
        }
        // On Windows, detach child processes from console window so subprocesses never leak
        // raw console/stderr bytes into an active TUI alternate screen (Wave 6).
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        // Apply persistent env snapshot + per-call env overrides.
        {
            let snap = self.env_snapshot.lock();
            for (k, v) in snap.iter() {
                cmd.env(k, v);
            }
        }
        for (k, v) in &request.env {
            cmd.env(k, v);
        }

        let mut child = cmd.spawn()?;
        let mut sandbox_guard = if self.os_sandbox_enabled {
            child.id().and_then(|pid| {
                hermes_os::ProcessSandboxGuard::attach_pid(pid, &self.os_limits).ok()
            })
        } else {
            None
        };
        if let Some(ref stdin_text) = request.stdin_data
            && let Some(mut stdin) = child.stdin.take()
        {
            let _ = stdin.write_all(stdin_text.as_bytes()).await;
            let _ = stdin.shutdown().await;
        }

        let output_fut = child.wait_with_output();
        let wait_res = tokio::select! {
            _ = request.cancel.cancelled() => {
                if let Some(ref g) = sandbox_guard {
                    let _ = g.terminate();
                }
                return Ok(ExecOutput {
                    output: "[Command interrupted]".to_string(),
                    returncode: EXIT_CODE_INTERRUPTED,
                    timed_out: false,
                    interrupted: true,
                    cwd: Some(effective_cwd),
                });
            }
            res = tokio::time::timeout(request.timeout, output_fut) => res,
        };

        let Ok(io_res) = wait_res else {
            if let Some(ref g) = sandbox_guard {
                let _ = g.terminate();
            }
            return Ok(ExecOutput {
                output: format!("[Command timed out after {}s]", request.timeout.as_secs()),
                returncode: EXIT_CODE_TIMEOUT,
                timed_out: true,
                interrupted: false,
                cwd: Some(effective_cwd),
            });
        };

        let out = io_res?;
        if let Some(ref mut g) = sandbox_guard {
            g.disarm();
        }
        let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !stderr.is_empty() {
            if !combined.is_empty() && !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push_str(&stderr);
        }

        let (cleaned_output, new_cwd) = strip_cwd_marker(&combined, &marker);
        if let Some(ref updated) = new_cwd
            && !updated.is_empty()
        {
            *self.cwd.lock() = updated.clone();
        }

        Ok(ExecOutput {
            output: cleaned_output,
            returncode: out.status.code().unwrap_or(-1),
            timed_out: false,
            interrupted: false,
            cwd: new_cwd.or(Some(effective_cwd)),
        })
    }

    async fn fetch_file(&self, remote_path: &str) -> SandboxResult<Vec<u8>> {
        let full = resolve_local_path(&self.cwd(), remote_path);
        fs::read(&full).map_err(|e| SandboxError::FileFetch(format!("{}: {e}", full.display())))
    }

    async fn fetch_realpath(&self, remote_path: &str) -> SandboxResult<String> {
        let full = resolve_local_path(&self.cwd(), remote_path);
        let canon = fs::canonicalize(&full)
            .map_err(|e| SandboxError::FileFetch(format!("{}: {e}", full.display())))?;
        Ok(canon.to_string_lossy().into_owned())
    }

    async fn start_process(&self, command: &str, cwd: Option<&str>) -> SandboxResult<String> {
        let effective_cwd = cwd
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| self.cwd.lock().clone());
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("powershell.exe");
            c.args(["-NoProfile", "-NonInteractive", "-Command", command]);
            c
        } else {
            let mut c = Command::new("bash");
            c.args(["-c", command]);
            c
        };
        cmd.current_dir(&effective_cwd)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            cmd.process_group(0);
        }
        // On Windows, detach child processes from console window so subprocesses never leak
        // raw console/stderr bytes into an active TUI alternate screen (Wave 6).
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let child = cmd.spawn()?;
        Ok(self.processes.register(command.to_owned(), child))
    }

    async fn poll_process(&self, process_id: &str) -> SandboxResult<ProcessStatus> {
        self.processes.poll(process_id).await
    }

    async fn write_stdin(&self, process_id: &str, data: &str) -> SandboxResult<()> {
        self.processes.write_stdin(process_id, data).await
    }

    async fn kill_process(&self, process_id: &str) -> SandboxResult<()> {
        self.processes.kill(process_id).await
    }

    async fn cleanup(&self) -> SandboxResult<()> {
        self.processes.kill_all().await;
        Ok(())
    }
}

fn strip_cwd_marker(raw: &str, marker: &str) -> (String, Option<String>) {
    let mut new_cwd = None;
    let mut kept_lines = Vec::new();
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix(marker) {
            new_cwd = Some(rest.trim().to_owned());
        } else {
            kept_lines.push(line);
        }
    }
    (kept_lines.join("\n"), new_cwd)
}
