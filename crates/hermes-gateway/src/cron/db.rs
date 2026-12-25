//! SQLite operational databases for the cron scheduler mirrored 1:1 from
//! `./reference/hermes-agent/cron/executions.py`, `delivery_queue.py`, and `notepad.py`:
//! - `executions.db`
//! - `deliveries.db`
//! - `notepad.db`

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::Utc;
use parking_lot::Mutex;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_NOTEPAD_KEY_CHARS: usize = 128;
pub const MAX_NOTEPAD_VALUE_BYTES: usize = 16 * 1024;
pub const MAX_NOTEPAD_JOB_TOTAL_BYTES: usize = 64 * 1024;

fn open_sqlite(path: &Path) -> Result<Connection, String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {e}"))?;
    }
    let conn = Connection::open(path).map_err(|e| format!("sqlite open failed: {e}"))?;
    conn.busy_timeout(std::time::Duration::from_secs(30))
        .map_err(|e| e.to_string())?;
    let _ = conn.pragma_update(None, "journal_mode", "WAL");
    let _ = conn.pragma_update(None, "synchronous", "FULL");
    Ok(conn)
}

// =============================================================================
// 1. executions.db (`cron/executions.py`)
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionRow {
    pub id: String,
    pub job_id: String,
    pub source: String,
    pub status: String,
    pub claimed_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub error: Option<String>,
    pub delivery_outcome: Option<String>,
    pub scheduled_instant: Option<String>,
}

pub struct ExecutionsDb {
    path: PathBuf,
    process_id: String,
    lock: Mutex<()>,
}

impl ExecutionsDb {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref().to_path_buf();
        let conn = open_sqlite(&path)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS executions (
                id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL,
                source TEXT NOT NULL,
                process_id TEXT NOT NULL,
                pid INTEGER NOT NULL,
                process_started_at INTEGER,
                status TEXT NOT NULL CHECK(status IN
                  ('claimed','running','completed','failed','unknown','cancelled','missed')),
                handoff_pending INTEGER NOT NULL DEFAULT 0,
                handoff_started_at REAL,
                claimed_at TEXT NOT NULL,
                started_at TEXT,
                finished_at TEXT,
                error TEXT,
                delivery_outcome TEXT,
                scheduled_instant TEXT,
                progress_at TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_executions_job_claimed
              ON executions(job_id, claimed_at DESC, id DESC);
            CREATE INDEX IF NOT EXISTS idx_executions_status_claimed
              ON executions(status, claimed_at DESC, id DESC);
            CREATE INDEX IF NOT EXISTS idx_executions_occurrence
              ON executions(job_id, scheduled_instant) WHERE status='completed';",
        )
        .map_err(|e| format!("init executions.db failed: {e}"))?;
        Ok(Self {
            path,
            process_id: Uuid::new_v4().simple().to_string(),
            lock: Mutex::new(()),
        })
    }

    pub fn claim_execution(
        &self,
        job_id: &str,
        source: &str,
        scheduled_instant: Option<&str>,
    ) -> Result<String, String> {
        let _g = self.lock.lock();
        let conn = open_sqlite(&self.path)?;
        let id = format!("exec_{}", Uuid::new_v4().simple());
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO executions
             (id, job_id, source, process_id, pid, status, claimed_at, scheduled_instant)
             VALUES (?1, ?2, ?3, ?4, ?5, 'claimed', ?6, ?7)",
            params![
                id,
                job_id,
                source,
                self.process_id,
                i64::from(std::process::id()),
                now,
                scheduled_instant,
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(id)
    }

    pub fn mark_running(&self, execution_id: &str) -> Result<(), String> {
        let _g = self.lock.lock();
        let conn = open_sqlite(&self.path)?;
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "UPDATE executions SET status='running', started_at=?1, progress_at=?1 WHERE id=?2",
            params![now, execution_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn touch_progress(&self, execution_id: &str) -> Result<(), String> {
        let _g = self.lock.lock();
        let conn = open_sqlite(&self.path)?;
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "UPDATE executions SET progress_at=?1 WHERE id=?2",
            params![now, execution_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn finish_execution(
        &self,
        execution_id: &str,
        status: &str,
        error: Option<&str>,
        delivery_outcome: Option<&str>,
    ) -> Result<(), String> {
        let _g = self.lock.lock();
        let conn = open_sqlite(&self.path)?;
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "UPDATE executions
             SET status=?1, finished_at=?2, error=?3, delivery_outcome=?4
             WHERE id=?5",
            params![status, now, error, delivery_outcome, execution_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_for_job(&self, job_id: &str) -> Result<Vec<ExecutionRow>, String> {
        let _g = self.lock.lock();
        let conn = open_sqlite(&self.path)?;
        let mut stmt = conn
            .prepare(
                "SELECT id, job_id, source, status, claimed_at, started_at, finished_at, error,
                        delivery_outcome, scheduled_instant
                 FROM executions WHERE job_id=?1 ORDER BY claimed_at DESC, id DESC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![job_id], |r| {
                Ok(ExecutionRow {
                    id: r.get(0)?,
                    job_id: r.get(1)?,
                    source: r.get(2)?,
                    status: r.get(3)?,
                    claimed_at: r.get(4)?,
                    started_at: r.get(5)?,
                    finished_at: r.get(6)?,
                    error: r.get(7)?,
                    delivery_outcome: r.get(8)?,
                    scheduled_instant: r.get(9)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }
}

// =============================================================================
// 2. deliveries.db (`cron/delivery_queue.py`)
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedDeliveryRow {
    pub execution_id: String,
    pub job_id: String,
    pub target: String,
    pub status: String,
    pub error: Option<String>,
    pub created_at: String,
    pub finished_at: Option<String>,
}

pub struct DeliveriesDb {
    path: PathBuf,
    lock: Mutex<()>,
}

impl DeliveriesDb {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref().to_path_buf();
        let conn = open_sqlite(&path)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS deliveries (
                execution_id TEXT NOT NULL,
                job_id TEXT NOT NULL,
                target TEXT NOT NULL,
                content TEXT NOT NULL,
                status TEXT NOT NULL CHECK(status IN
                  ('queued','claimed','delivered','failed','unknown','suppressed')),
                error TEXT,
                created_at TEXT NOT NULL,
                finished_at TEXT,
                PRIMARY KEY (execution_id, target)
            );
            CREATE TABLE IF NOT EXISTS delivery_tombstones (
                execution_id TEXT PRIMARY KEY,
                terminal_status TEXT NOT NULL CHECK(terminal_status IN
                  ('delivered','failed','unknown','suppressed')),
                finished_at TEXT NOT NULL
            );",
        )
        .map_err(|e| format!("init deliveries.db failed: {e}"))?;
        Ok(Self {
            path,
            lock: Mutex::new(()),
        })
    }

    pub fn enqueue(
        &self,
        execution_id: &str,
        job_id: &str,
        target: &str,
        content: &str,
    ) -> Result<(), String> {
        let _g = self.lock.lock();
        let conn = open_sqlite(&self.path)?;
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT OR REPLACE INTO deliveries
             (execution_id, job_id, target, content, status, created_at)
             VALUES (?1, ?2, ?3, ?4, 'queued', ?5)",
            params![execution_id, job_id, target, content, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn mark_terminal(
        &self,
        execution_id: &str,
        target: &str,
        status: &str,
        error: Option<&str>,
    ) -> Result<(), String> {
        let _g = self.lock.lock();
        let conn = open_sqlite(&self.path)?;
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "UPDATE deliveries
             SET status=?1, error=?2, finished_at=?3, content=''
             WHERE execution_id=?4 AND target=?5",
            params![status, error, now, execution_id, target],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_for_execution(&self, execution_id: &str) -> Result<Vec<QueuedDeliveryRow>, String> {
        let _g = self.lock.lock();
        let conn = open_sqlite(&self.path)?;
        let mut stmt = conn
            .prepare(
                "SELECT execution_id, job_id, target, status, error, created_at, finished_at
                 FROM deliveries WHERE execution_id=?1 ORDER BY target ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![execution_id], |r| {
                Ok(QueuedDeliveryRow {
                    execution_id: r.get(0)?,
                    job_id: r.get(1)?,
                    target: r.get(2)?,
                    status: r.get(3)?,
                    error: r.get(4)?,
                    created_at: r.get(5)?,
                    finished_at: r.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }
}

// =============================================================================
// 3. notepad.db (`cron/notepad.py`)
// =============================================================================

pub struct NotepadDb {
    path: PathBuf,
    lock: Mutex<()>,
}

impl NotepadDb {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref().to_path_buf();
        let conn = open_sqlite(&path)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS cron_notepad (
                job_id TEXT NOT NULL,
                key TEXT NOT NULL,
                value TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (job_id, key)
            );",
        )
        .map_err(|e| format!("init notepad.db failed: {e}"))?;
        Ok(Self {
            path,
            lock: Mutex::new(()),
        })
    }

    pub fn set_note(&self, job_id: &str, key: &str, value: &str) -> Result<(), String> {
        if job_id.is_empty() {
            return Err("job_id must be non-empty".to_string());
        }
        if key.is_empty() || key.chars().count() > MAX_NOTEPAD_KEY_CHARS {
            return Err(format!(
                "invalid notepad key length (1..={MAX_NOTEPAD_KEY_CHARS})"
            ));
        }
        if value.len() > MAX_NOTEPAD_VALUE_BYTES {
            return Err(format!(
                "notepad value exceeds {MAX_NOTEPAD_VALUE_BYTES} bytes"
            ));
        }
        let _g = self.lock.lock();
        let conn = open_sqlite(&self.path)?;
        let other_bytes: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(LENGTH(CAST(key AS BLOB)) + LENGTH(CAST(value AS BLOB))), 0)
                 FROM cron_notepad WHERE job_id=?1 AND key<>?2",
                params![job_id, key],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        let total = (other_bytes as usize) + key.len() + value.len();
        if total > MAX_NOTEPAD_JOB_TOTAL_BYTES {
            return Err(format!(
                "notepad full: job '{job_id}' would exceed {MAX_NOTEPAD_JOB_TOTAL_BYTES} bytes"
            ));
        }
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO cron_notepad (job_id, key, value, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(job_id, key) DO UPDATE SET value=excluded.value, updated_at=excluded.updated_at",
            params![job_id, key, value, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_note(&self, job_id: &str, key: &str) -> Result<Option<String>, String> {
        let _g = self.lock.lock();
        let conn = open_sqlite(&self.path)?;
        let res = conn.query_row(
            "SELECT value FROM cron_notepad WHERE job_id=?1 AND key=?2",
            params![job_id, key],
            |r| r.get(0),
        );
        match res {
            Ok(v) => Ok(Some(v)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn list_notes(&self, job_id: &str) -> Result<BTreeMap<String, String>, String> {
        let _g = self.lock.lock();
        let conn = open_sqlite(&self.path)?;
        let mut stmt = conn
            .prepare("SELECT key, value FROM cron_notepad WHERE job_id=?1 ORDER BY key ASC")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![job_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|e| e.to_string())?;
        let mut map = BTreeMap::new();
        for row in rows {
            let (k, v) = row.map_err(|e| e.to_string())?;
            map.insert(k, v);
        }
        Ok(map)
    }

    pub fn clear_job(&self, job_id: &str) -> Result<usize, String> {
        let _g = self.lock.lock();
        let conn = open_sqlite(&self.path)?;
        conn.execute("DELETE FROM cron_notepad WHERE job_id=?1", params![job_id])
            .map_err(|e| e.to_string())
    }
}
