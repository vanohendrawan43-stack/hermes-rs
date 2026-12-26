//! Cron execution engine (`prompt`, `script`, `monitor`), 60s ticker loop,
//! inactivity watchdog cancellation, and multi-target delivery mirrored from
//! `./reference/hermes-agent/cron/scheduler.py` and `cron/monitor.py`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use hermes_memory::fs_utils::atomic_write_text;
use hermes_types::traits::{CronJobRecord, CronStore};
use parking_lot::Mutex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::GatewayAgentFactory;
use crate::adapter::PlatformAdapter;
use crate::cron::db::{DeliveriesDb, ExecutionsDb, NotepadDb};
use crate::cron::schedule::{
    DEFAULT_GRACE_SECONDS, is_within_grace, next_run_after, normalize_grace_minutes,
    normalize_timezone, parse_schedule,
};
use crate::cron::store::FileCronStore;
use crate::delivery::{DeliveryLedger, DeliveryRecord, DeliveryTarget, is_silence_narration};
use crate::session::Platform;

/// Hash monitor output as exact UTF-8 bytes (`cron/monitor.py::hash_monitor_output`).
pub fn hash_monitor_output(output: &str) -> String {
    hex::encode(Sha256::digest(output.as_bytes()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRunOutcome {
    pub execution_id: String,
    pub status: String,
    pub output: String,
    pub suppressed: bool,
}

/// Complete cron scheduler & runner coordinating `jobs.json`, SQLite operational DBs,
/// `AIAgent` prompt execution, script & monitor execution, inactivity watchdog, and multi-target delivery.
pub struct CronRunner {
    pub cron_dir: PathBuf,
    pub store: Arc<FileCronStore>,
    pub executions: Arc<ExecutionsDb>,
    pub deliveries: Arc<DeliveriesDb>,
    pub notepad: Arc<NotepadDb>,
    pub delivery_ledger: Arc<DeliveryLedger>,
    factory: GatewayAgentFactory,
    adapters: Mutex<BTreeMap<Platform, Arc<dyn PlatformAdapter>>>,
    pub inactivity_timeout: Duration,
}

impl CronRunner {
    pub fn new(cron_dir: impl AsRef<Path>, factory: GatewayAgentFactory) -> Result<Self, String> {
        let dir = cron_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Ok(Self {
            store: Arc::new(FileCronStore::new(&dir)),
            executions: Arc::new(ExecutionsDb::open(dir.join("executions.db"))?),
            deliveries: Arc::new(DeliveriesDb::open(dir.join("deliveries.db"))?),
            notepad: Arc::new(NotepadDb::open(dir.join("notepad.db"))?),
            delivery_ledger: Arc::new(DeliveryLedger::load(dir.join("delivery_ledger.json"))),
            cron_dir: dir,
            factory,
            adapters: Mutex::new(BTreeMap::new()),
            inactivity_timeout: Duration::from_secs(300),
        })
    }

    pub fn with_inactivity_timeout(mut self, timeout: Duration) -> Self {
        self.inactivity_timeout = timeout;
        self
    }

    pub fn register_adapter(&self, adapter: Arc<dyn PlatformAdapter>) {
        self.adapters.lock().insert(adapter.platform(), adapter);
    }

    fn monitor_snapshot_path(&self, job_id: &str) -> PathBuf {
        self.cron_dir
            .join("output")
            .join(job_id)
            .join("monitor_last_output.txt")
    }

    async fn run_shell_command(
        command: &str,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<String, String> {
        #[cfg(windows)]
        let mut cmd = {
            let mut c = Command::new("powershell.exe");
            c.args(["-NoProfile", "-NonInteractive", "-Command", command]);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = Command::new("sh");
            c.args(["-c", command]);
            c
        };

        cmd.stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn script command: {e}"))?;

        tokio::select! {
            _ = cancel.cancelled() => {
                Err("cancelled by watchdog".to_string())
            }
            res = tokio::time::timeout(timeout, child.wait_with_output()) => {
                match res {
                    Ok(Ok(out)) => {
                        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
                        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
                        if out.status.success() {
                            Ok(stdout)
                        } else {
                            Err(format!(
                                "script exited with {:?}: {}",
                                out.status.code(),
                                if stderr.is_empty() { stdout } else { stderr }
                            ))
                        }
                    }
                    Ok(Err(e)) => Err(format!("script wait failed: {e}")),
                    Err(_) => Err("script timed out".to_string()),
                }
            }
        }
    }

    /// Execute a single `CronJobRecord` (`prompt`, `script`, or `monitor`) with watchdog cancellation
    /// and multi-target delivery.
    pub async fn execute_job(
        &self,
        job: &CronJobRecord,
        source: &str,
        scheduled_instant: Option<&str>,
    ) -> Result<JobRunOutcome, String> {
        let exec_id = self
            .executions
            .claim_execution(&job.id, source, scheduled_instant)?;
        self.executions.mark_running(&exec_id)?;

        let job_cancel = CancellationToken::new();
        let watchdog_cancel = job_cancel.clone();
        let timeout = self.inactivity_timeout;
        let watchdog = tokio::spawn(async move {
            tokio::time::sleep(timeout).await;
            watchdog_cancel.cancel();
        });

        let job_kind = job
            .extra
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("prompt");

        let run_result: Result<(String, bool), String> = match job_kind {
            "script" => {
                let script_cmd = job
                    .extra
                    .get("script")
                    .and_then(Value::as_str)
                    .unwrap_or(job.prompt.as_str());
                let script_timeout = job
                    .extra
                    .get("timeout_seconds")
                    .and_then(Value::as_u64)
                    .map(Duration::from_secs)
                    .unwrap_or_else(|| {
                        self.inactivity_timeout
                            .saturating_mul(4)
                            .max(Duration::from_secs(60))
                    });
                Self::run_shell_command(script_cmd, script_timeout, job_cancel.clone())
                    .await
                    .map(|out| (out, false))
            }
            "monitor" => {
                let mon_cmd = job
                    .extra
                    .get("monitor_script")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let mon_timeout = job
                    .extra
                    .get("timeout_seconds")
                    .and_then(Value::as_u64)
                    .map(Duration::from_secs)
                    .unwrap_or(Duration::from_secs(30));
                match Self::run_shell_command(mon_cmd, mon_timeout, job_cancel.clone()).await {
                    Err(e) => Err(format!("monitor source failed: {e}")),
                    Ok(new_output) => {
                        let new_hash = hash_monitor_output(&new_output);
                        let snap_path = self.monitor_snapshot_path(&job.id);
                        let prev_output = std::fs::read_to_string(&snap_path).ok();
                        let prev_hash = prev_output.as_deref().map(hash_monitor_output);
                        if prev_hash.as_deref() == Some(new_hash.as_str()) {
                            Ok((String::new(), true))
                        } else {
                            let _ = atomic_write_text(&snap_path, &new_output, ".monitor.");
                            let block = match prev_output {
                                None => format!(
                                    "## Monitor Baseline (first run)\n\n```\n{new_output}\n```\n\n{}",
                                    job.prompt
                                ),
                                Some(old) => format!(
                                    "## MONITOR CHANGE DETECTED\n\nPrevious:\n```\n{old}\n```\nCurrent:\n```\n{new_output}\n```\n\n{}",
                                    job.prompt
                                ),
                            };
                            self.run_prompt_with_agent(job, &block, job_cancel.clone())
                                .await
                                .map(|t| (t, false))
                        }
                    }
                }
            }
            _ => {
                let mut prompt = job.prompt.clone();
                if let Ok(notes) = self.notepad.list_notes(&job.id)
                    && !notes.is_empty()
                {
                    let mut ctx = String::from("## Cron Notepad\n");
                    for (k, v) in notes {
                        ctx.push_str(&format!("- {k}: {v}\n"));
                    }
                    ctx.push('\n');
                    ctx.push_str(&prompt);
                    prompt = ctx;
                }
                self.run_prompt_with_agent(job, &prompt, job_cancel.clone())
                    .await
                    .map(|t| (t, false))
            }
        };

        watchdog.abort();

        match run_result {
            Ok((output, suppressed)) => {
                let delivery_outcome = if suppressed || is_silence_narration(&output) {
                    "suppressed".to_string()
                } else {
                    self.deliver_output(&exec_id, job, &output).await
                };
                self.executions.finish_execution(
                    &exec_id,
                    "completed",
                    None,
                    Some(&delivery_outcome),
                )?;
                Ok(JobRunOutcome {
                    execution_id: exec_id,
                    status: "completed".to_string(),
                    output,
                    suppressed,
                })
            }
            Err(err) => {
                let status = if job_cancel.is_cancelled() || err.contains("cancelled") {
                    "cancelled"
                } else {
                    "failed"
                };
                self.executions
                    .finish_execution(&exec_id, status, Some(&err), None)?;
                Ok(JobRunOutcome {
                    execution_id: exec_id,
                    status: status.to_string(),
                    output: String::new(),
                    suppressed: false,
                })
            }
        }
    }

    async fn run_prompt_with_agent(
        &self,
        job: &CronJobRecord,
        prompt: &str,
        cancel: CancellationToken,
    ) -> Result<String, String> {
        let sid = format!("cron_{}", job.id);
        let model = job.extra.get("model").and_then(Value::as_str);
        let mut agent = (self.factory)(&sid, model)?;
        let interrupts = Arc::clone(&agent.interrupts);
        let cancel_bridge = tokio::spawn(async move {
            cancel.cancelled().await;
            interrupts.interrupt(Some("cron:watchdog"), true).await;
        });
        let res = agent
            .run_conversation(prompt)
            .await
            .map(|o| o.final_text)
            .map_err(|e| e.to_string());
        cancel_bridge.abort();
        res
    }

    fn parse_delivery_targets(deliver: Option<&Value>) -> Vec<String> {
        match deliver {
            Some(Value::String(s)) if !s.trim().is_empty() => vec![s.trim().to_string()],
            Some(Value::Array(arr)) => arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        }
    }

    async fn deliver_output(&self, exec_id: &str, job: &CronJobRecord, output: &str) -> String {
        let targets = Self::parse_delivery_targets(job.deliver.as_ref());
        if targets.is_empty() {
            return "none".to_string();
        }
        let mut delivered_count = 0usize;
        let mut failed_count = 0usize;

        for raw_target in &targets {
            let _ = self
                .deliveries
                .enqueue(exec_id, &job.id, raw_target, output);
            match DeliveryTarget::parse(raw_target) {
                Some(DeliveryTarget::Explicit { platform, chat_id }) => {
                    let adapter_opt = self.adapters.lock().get(&platform).cloned();
                    if let Some(adapter) = adapter_opt {
                        match adapter.send(&chat_id, output, None).await {
                            Ok(res) if res.success => {
                                delivered_count += 1;
                                let _ = self.deliveries.mark_terminal(
                                    exec_id,
                                    raw_target,
                                    "delivered",
                                    None,
                                );
                                let _ = self.delivery_ledger.record(DeliveryRecord {
                                    delivery_id: format!("{exec_id}:{raw_target}"),
                                    platform,
                                    chat_id,
                                    success: true,
                                    message_id: res.message_id,
                                    error: None,
                                    timestamp: Utc::now(),
                                });
                            }
                            Ok(res) => {
                                failed_count += 1;
                                let _ = self.deliveries.mark_terminal(
                                    exec_id,
                                    raw_target,
                                    "failed",
                                    res.error.as_deref(),
                                );
                            }
                            Err(e) => {
                                failed_count += 1;
                                let _ = self.deliveries.mark_terminal(
                                    exec_id,
                                    raw_target,
                                    "failed",
                                    Some(&e),
                                );
                            }
                        }
                    } else {
                        failed_count += 1;
                        let _ = self.deliveries.mark_terminal(
                            exec_id,
                            raw_target,
                            "failed",
                            Some("adapter not registered"),
                        );
                    }
                }
                Some(DeliveryTarget::Local { path }) => {
                    let full = self.cron_dir.join("output").join(&job.id).join(path);
                    match atomic_write_text(&full, output, ".cron_out.") {
                        Ok(()) => {
                            delivered_count += 1;
                            let _ = self.deliveries.mark_terminal(
                                exec_id,
                                raw_target,
                                "delivered",
                                None,
                            );
                        }
                        Err(e) => {
                            failed_count += 1;
                            let msg = e.to_string();
                            let _ = self.deliveries.mark_terminal(
                                exec_id,
                                raw_target,
                                "failed",
                                Some(&msg),
                            );
                        }
                    }
                }
                _ => {
                    let _ = self.deliveries.mark_terminal(
                        exec_id,
                        raw_target,
                        "suppressed",
                        Some("unroutable target"),
                    );
                }
            }
        }

        if failed_count == 0 && delivered_count > 0 {
            "delivered".to_string()
        } else if delivered_count > 0 {
            "partial".to_string()
        } else {
            "failed".to_string()
        }
    }

    /// Scan `jobs.json` for due jobs at `now`, execute due jobs, advance `next_run_at`,
    /// and book missed occurrences when past their grace window.
    pub async fn run_tick(&self, now: DateTime<Utc>) -> Result<Vec<JobRunOutcome>, String> {
        let jobs = self.store.list_jobs().await.map_err(|e| e.to_string())?;
        let mut outcomes = Vec::new();
        for mut job in jobs {
            if !job.enabled {
                continue;
            }
            let sched = match parse_schedule(&job.schedule, now) {
                Ok(s) => s,
                Err(_) => continue,
            };
            let tz = normalize_timezone(job.timezone.as_deref()).unwrap_or(None);
            let grace_secs = job
                .extra
                .get("grace_minutes")
                .and_then(Value::as_i64)
                .and_then(|m| normalize_grace_minutes(Some(m)).ok().flatten())
                .map(|m| m * 60)
                .unwrap_or(DEFAULT_GRACE_SECONDS);

            let due_at = match job
                .next_run_at
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|d| d.with_timezone(&Utc))
            {
                Some(dt) => dt,
                None => {
                    if let Ok(Some(next)) = next_run_after(&sched, now, tz) {
                        job.next_run_at = Some(next.to_rfc3339());
                        let _ = self.store.upsert_job(job).await;
                    }
                    continue;
                }
            };

            if now < due_at {
                continue;
            }

            let due_iso = due_at.to_rfc3339();
            if is_within_grace(due_at, now, grace_secs) {
                let outcome = self.execute_job(&job, "ticker", Some(&due_iso)).await?;
                outcomes.push(outcome);
            } else {
                let exec_id = self
                    .executions
                    .claim_execution(&job.id, "ticker", Some(&due_iso))?;
                self.executions.finish_execution(
                    &exec_id,
                    "missed",
                    Some("past grace window"),
                    None,
                )?;
            }

            match next_run_after(&sched, now, tz) {
                Ok(Some(next)) => {
                    job.next_run_at = Some(next.to_rfc3339());
                }
                _ => {
                    job.enabled = false;
                    job.next_run_at = None;
                }
            }
            let _ = self.store.upsert_job(job).await;
        }
        Ok(outcomes)
    }

    /// Spawn the background scheduler ticker (default 60s in production, configurable for tests).
    pub fn spawn_ticker(
        self: &Arc<Self>,
        interval: Duration,
        cancel: CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        let runner = Arc::clone(self);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = ticker.tick() => {
                        if let Err(e) = runner.run_tick(Utc::now()).await {
                            hermes_types::redaction::log_stderr(
                                "ERROR",
                                "cron",
                                &format!("cron tick failed: {e}"),
                            );
                        }
                    }
                }
            }
        })
    }
}
