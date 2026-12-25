//! Shell hooks (`agent/shell_hooks/`) and verification evidence (`agent/verify/`).

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::CoreResult;

/// Hook lifecycle event name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    PreTurn,
    PostTurn,
    PreToolCall,
    PostToolCall,
    SessionStart,
    SessionEnd,
}

/// Configured shell hook entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellHook {
    pub event: HookEvent,
    pub command: String,
    #[serde(default = "default_hook_timeout")]
    pub timeout_secs: u64,
}

fn default_hook_timeout() -> u64 {
    15
}

/// Outcome of executing a shell hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookOutcome {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Executes registered shell hooks on Windows (`cmd /C`) and POSIX (`sh -c`).
#[derive(Debug, Default, Clone)]
pub struct HookRunner {
    hooks: Vec<ShellHook>,
}

impl HookRunner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, hook: ShellHook) {
        self.hooks.push(hook);
    }

    pub async fn run_event(&self, event: HookEvent, cwd: &Path) -> CoreResult<Vec<HookOutcome>> {
        let mut outcomes = Vec::new();
        for hook in self.hooks.iter().filter(|h| h.event == event) {
            let mut cmd = if cfg!(windows) {
                let mut c = Command::new("cmd");
                c.args(["/C", &hook.command]);
                c
            } else {
                let mut c = Command::new("sh");
                c.args(["-c", &hook.command]);
                c
            };
            cmd.current_dir(cwd);
            let output = tokio::time::timeout(Duration::from_secs(hook.timeout_secs), cmd.output())
                .await
                .map_err(|_| {
                    std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("hook timed out after {}s", hook.timeout_secs),
                    )
                })??;
            outcomes.push(HookOutcome {
                exit_code: output.status.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            });
        }
        Ok(outcomes)
    }
}

/// Verification evidence record (`agent/verify/`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationEvidence {
    pub claim: String,
    pub command: String,
    pub exit_code: i32,
    pub passed: bool,
    pub snippet: String,
}
