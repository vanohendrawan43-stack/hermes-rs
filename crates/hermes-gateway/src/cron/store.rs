//! Locked, atomic `jobs.json` persistence implementing `hermes_types::traits::CronStore`
//! mirrored from `./reference/hermes-agent/cron/jobs.py`.

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use hermes_memory::fs_utils::atomic_write_text;
use hermes_types::traits::{CronJobRecord, CronStore};
use hermes_types::{HermesError, Result as HermesResult};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct JobsFilePayload {
    #[serde(default)]
    jobs: Vec<CronJobRecord>,
}

/// File-backed `CronStore` persisting `<cron_dir>/jobs.json` under an OS advisory file lock.
pub struct FileCronStore {
    cron_dir: PathBuf,
    in_proc_lock: Mutex<()>,
}

impl FileCronStore {
    pub fn new(cron_dir: impl AsRef<Path>) -> Self {
        Self {
            cron_dir: cron_dir.as_ref().to_path_buf(),
            in_proc_lock: Mutex::new(()),
        }
    }

    pub fn jobs_path(&self) -> PathBuf {
        self.cron_dir.join("jobs.json")
    }

    fn lock_path(&self) -> PathBuf {
        self.cron_dir.join(".jobs.lock")
    }

    fn with_file_lock<T>(&self, f: impl FnOnce(&Path) -> HermesResult<T>) -> HermesResult<T> {
        let _guard = self.in_proc_lock.lock();
        std::fs::create_dir_all(&self.cron_dir)?;
        let lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(self.lock_path())?;
        lock_file.lock().map_err(|e| {
            HermesError::Io(std::io::Error::other(format!(
                "failed to lock jobs.json: {e}"
            )))
        })?;
        let res = f(&self.jobs_path());
        let _ = lock_file.unlock();
        res
    }

    fn read_jobs_unlocked(path: &Path) -> HermesResult<Vec<CronJobRecord>> {
        if !path.exists() {
            return Ok(Vec::new());
        }
        let raw = std::fs::read_to_string(path)?;
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }
        let payload: JobsFilePayload = serde_json::from_str(&raw)?;
        Ok(payload.jobs)
    }

    fn write_jobs_unlocked(path: &Path, jobs: &[CronJobRecord]) -> HermesResult<()> {
        let payload = JobsFilePayload {
            jobs: jobs.to_vec(),
        };
        let text = serde_json::to_string_pretty(&payload)?;
        atomic_write_text(path, &text, ".jobs.").map_err(|e| {
            HermesError::Io(std::io::Error::other(format!(
                "atomic write jobs.json failed: {e}"
            )))
        })
    }

    pub fn pause_job(&self, id: &str) -> HermesResult<bool> {
        self.with_file_lock(|path| {
            let mut jobs = Self::read_jobs_unlocked(path)?;
            if let Some(job) = jobs.iter_mut().find(|j| j.id == id) {
                job.enabled = false;
                Self::write_jobs_unlocked(path, &jobs)?;
                return Ok(true);
            }
            Ok(false)
        })
    }

    pub fn resume_job(&self, id: &str) -> HermesResult<bool> {
        self.with_file_lock(|path| {
            let mut jobs = Self::read_jobs_unlocked(path)?;
            if let Some(job) = jobs.iter_mut().find(|j| j.id == id) {
                job.enabled = true;
                Self::write_jobs_unlocked(path, &jobs)?;
                return Ok(true);
            }
            Ok(false)
        })
    }
}

#[async_trait]
impl CronStore for FileCronStore {
    async fn list_jobs(&self) -> HermesResult<Vec<CronJobRecord>> {
        self.with_file_lock(Self::read_jobs_unlocked)
    }

    async fn get_job(&self, id: &str) -> HermesResult<Option<CronJobRecord>> {
        self.with_file_lock(|path| {
            let jobs = Self::read_jobs_unlocked(path)?;
            Ok(jobs.into_iter().find(|j| j.id == id))
        })
    }

    async fn upsert_job(&self, job: CronJobRecord) -> HermesResult<CronJobRecord> {
        self.with_file_lock(|path| {
            let mut jobs = Self::read_jobs_unlocked(path)?;
            if let Some(existing) = jobs.iter_mut().find(|j| j.id == job.id) {
                *existing = job.clone();
            } else {
                jobs.push(job.clone());
            }
            Self::write_jobs_unlocked(path, &jobs)?;
            Ok(job)
        })
    }

    async fn delete_job(&self, id: &str) -> HermesResult<bool> {
        self.with_file_lock(|path| {
            let mut jobs = Self::read_jobs_unlocked(path)?;
            let before = jobs.len();
            jobs.retain(|j| j.id != id);
            let removed = jobs.len() < before;
            if removed {
                Self::write_jobs_unlocked(path, &jobs)?;
            }
            Ok(removed)
        })
    }
}
