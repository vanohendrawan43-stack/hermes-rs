//! Time-Travel Session Replay & A/B Eval persistence (`ext_replay_traces` & `ext_eval_runs`, Fase 12).
//!
//! Isolated extension tables using the `ext_*` prefix — zero modifications to the 20 core `state.db` v35 tables.

use std::sync::Arc;

use chrono::Utc;
use hermes_types::{HermesError, Result as HermesResult};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::sqlite::SessionDb;

/// Ensure `ext_replay_traces` and `ext_eval_runs` exist on `db` without touching core v35 tables.
pub fn ensure_replay_schema(db: &SessionDb) -> HermesResult<()> {
    db.with_write_tx(|conn| {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS ext_replay_traces (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                turn_index INTEGER NOT NULL,
                system_prompt_hash TEXT NOT NULL,
                messages_json TEXT NOT NULL,
                tool_calls_json TEXT NOT NULL,
                tool_results_json TEXT NOT NULL,
                model TEXT NOT NULL,
                latency_ms INTEGER NOT NULL DEFAULT 0,
                input_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                cost_usd REAL NOT NULL DEFAULT 0.0,
                created_at TEXT NOT NULL,
                UNIQUE(session_id, turn_index)
            );
            CREATE INDEX IF NOT EXISTS idx_ext_replay_sess
                ON ext_replay_traces(session_id, turn_index);

            CREATE TABLE IF NOT EXISTS ext_eval_runs (
                eval_id TEXT PRIMARY KEY,
                source_session_id TEXT NOT NULL,
                fork_turn_index INTEGER NOT NULL,
                candidates_json TEXT NOT NULL,
                summary_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_ext_eval_src
                ON ext_eval_runs(source_session_id, created_at DESC);",
        )?;
        Ok(())
    })
    .map_err(|e| HermesError::Io(std::io::Error::other(e.to_string())))
}

/// Deterministic SHA-256 hex digest of a system prompt.
pub fn hash_system_prompt(prompt: &str) -> String {
    hex::encode(Sha256::digest(prompt.as_bytes()))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayTraceRecord {
    pub session_id: String,
    pub turn_index: usize,
    pub system_prompt_hash: String,
    pub messages_json: String,
    pub tool_calls_json: String,
    pub tool_results_json: String,
    pub model: String,
    pub latency_ms: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalRunRecord {
    pub eval_id: String,
    pub source_session_id: String,
    pub fork_turn_index: usize,
    pub candidates_json: String,
    pub summary_json: String,
    pub created_at: String,
}

/// SQLite-backed store for `ext_replay_traces` and `ext_eval_runs`.
pub struct ReplayStore {
    db: Arc<SessionDb>,
}

impl ReplayStore {
    pub fn new(db: Arc<SessionDb>) -> HermesResult<Self> {
        ensure_replay_schema(&db)?;
        Ok(Self { db })
    }

    pub fn record_trace(&self, trace: &ReplayTraceRecord) -> HermesResult<()> {
        let created = if trace.created_at.is_empty() {
            Utc::now().to_rfc3339()
        } else {
            trace.created_at.clone()
        };
        self.db
            .with_write_tx(|conn| {
                conn.execute(
                    "INSERT INTO ext_replay_traces
                     (session_id, turn_index, system_prompt_hash, messages_json, tool_calls_json,
                      tool_results_json, model, latency_ms, input_tokens, output_tokens, cost_usd, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                     ON CONFLICT(session_id, turn_index) DO UPDATE SET
                       system_prompt_hash=excluded.system_prompt_hash,
                       messages_json=excluded.messages_json,
                       tool_calls_json=excluded.tool_calls_json,
                       tool_results_json=excluded.tool_results_json,
                       model=excluded.model,
                       latency_ms=excluded.latency_ms,
                       input_tokens=excluded.input_tokens,
                       output_tokens=excluded.output_tokens,
                       cost_usd=excluded.cost_usd,
                       created_at=excluded.created_at",
                    params![
                        trace.session_id,
                        trace.turn_index as i64,
                        trace.system_prompt_hash,
                        trace.messages_json,
                        trace.tool_calls_json,
                        trace.tool_results_json,
                        trace.model,
                        trace.latency_ms as i64,
                        trace.input_tokens as i64,
                        trace.output_tokens as i64,
                        trace.cost_usd,
                        created,
                    ],
                )?;
                Ok(())
            })
            .map_err(|e| HermesError::Io(std::io::Error::other(e.to_string())))
    }

    pub fn next_turn_index(&self, session_id: &str) -> HermesResult<usize> {
        self.db
            .with_read(|conn| {
                let count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM ext_replay_traces WHERE session_id=?1",
                    params![session_id],
                    |r| r.get(0),
                )?;
                Ok(count as usize)
            })
            .map_err(|e| HermesError::Io(std::io::Error::other(e.to_string())))
    }

    pub fn list_traces(&self, session_id: &str) -> HermesResult<Vec<ReplayTraceRecord>> {
        self.db
            .with_read(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT session_id, turn_index, system_prompt_hash, messages_json,
                            tool_calls_json, tool_results_json, model, latency_ms,
                            input_tokens, output_tokens, cost_usd, created_at
                     FROM ext_replay_traces
                     WHERE session_id=?1
                     ORDER BY turn_index ASC",
                )?;
                let rows = stmt.query_map(params![session_id], |r| {
                    Ok(ReplayTraceRecord {
                        session_id: r.get(0)?,
                        turn_index: r.get::<_, i64>(1)? as usize,
                        system_prompt_hash: r.get(2)?,
                        messages_json: r.get(3)?,
                        tool_calls_json: r.get(4)?,
                        tool_results_json: r.get(5)?,
                        model: r.get(6)?,
                        latency_ms: r.get::<_, i64>(7)? as u64,
                        input_tokens: r.get::<_, i64>(8)? as u64,
                        output_tokens: r.get::<_, i64>(9)? as u64,
                        cost_usd: r.get(10)?,
                        created_at: r.get(11)?,
                    })
                })?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?);
                }
                Ok(out)
            })
            .map_err(|e| HermesError::Io(std::io::Error::other(e.to_string())))
    }

    pub fn get_trace(
        &self,
        session_id: &str,
        turn_index: usize,
    ) -> HermesResult<Option<ReplayTraceRecord>> {
        let traces = self.list_traces(session_id)?;
        Ok(traces.into_iter().find(|t| t.turn_index == turn_index))
    }

    pub fn save_eval_run(&self, run: &EvalRunRecord) -> HermesResult<()> {
        let created = if run.created_at.is_empty() {
            Utc::now().to_rfc3339()
        } else {
            run.created_at.clone()
        };
        self.db
            .with_write_tx(|conn| {
                conn.execute(
                    "INSERT OR REPLACE INTO ext_eval_runs
                     (eval_id, source_session_id, fork_turn_index, candidates_json, summary_json, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        run.eval_id,
                        run.source_session_id,
                        run.fork_turn_index as i64,
                        run.candidates_json,
                        run.summary_json,
                        created,
                    ],
                )?;
                Ok(())
            })
            .map_err(|e| HermesError::Io(std::io::Error::other(e.to_string())))
    }

    pub fn list_eval_runs(
        &self,
        source_session_id: Option<&str>,
    ) -> HermesResult<Vec<EvalRunRecord>> {
        self.db
            .with_read(|conn| {
                let mut out = Vec::new();
                if let Some(sid) = source_session_id {
                    let mut stmt = conn.prepare(
                        "SELECT eval_id, source_session_id, fork_turn_index, candidates_json, summary_json, created_at
                         FROM ext_eval_runs WHERE source_session_id=?1 ORDER BY created_at DESC",
                    )?;
                    let rows = stmt.query_map(params![sid], |r| {
                        Ok(EvalRunRecord {
                            eval_id: r.get(0)?,
                            source_session_id: r.get(1)?,
                            fork_turn_index: r.get::<_, i64>(2)? as usize,
                            candidates_json: r.get(3)?,
                            summary_json: r.get(4)?,
                            created_at: r.get(5)?,
                        })
                    })?;
                    for row in rows {
                        out.push(row?);
                    }
                } else {
                    let mut stmt = conn.prepare(
                        "SELECT eval_id, source_session_id, fork_turn_index, candidates_json, summary_json, created_at
                         FROM ext_eval_runs ORDER BY created_at DESC LIMIT 100",
                    )?;
                    let rows = stmt.query_map([], |r| {
                        Ok(EvalRunRecord {
                            eval_id: r.get(0)?,
                            source_session_id: r.get(1)?,
                            fork_turn_index: r.get::<_, i64>(2)? as usize,
                            candidates_json: r.get(3)?,
                            summary_json: r.get(4)?,
                            created_at: r.get(5)?,
                        })
                    })?;
                    for row in rows {
                        out.push(row?);
                    }
                }
                Ok(out)
            })
            .map_err(|e| HermesError::Io(std::io::Error::other(e.to_string())))
    }
}
