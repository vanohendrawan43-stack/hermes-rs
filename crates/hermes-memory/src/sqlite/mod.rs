//! SQLite `state.db` v35 + FTS5 v3 persistence store mirrored 1:1 from
//! `persistence/sqlite/{_holder,_backend,_schema,_schema_ddl}.py` & `session_retention.py`.

pub mod schema;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hermes_types::config::DatabaseConfig;
use hermes_types::wire::{FinishReason, Message, MessageContent, Role, TokenUsage};
use parking_lot::Mutex;
use rand::Rng;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::sqlite::schema::{
    DEFERRED_INDEX_SQL, FTS_SQL, FTS_STORAGE_VERSION, FTS_TRIGRAM_SQL, SCHEMA_SQL, SCHEMA_VERSION,
    SESSIONS_LIST_REVISION_SQL, STATE_META_INDEXES_SQL,
};
use crate::{MemoryError, MemoryResult};

const WRITE_PATIENCE_DEFAULT: Duration = Duration::from_secs(20);
const CHECKPOINT_EVERY_N_WRITES: u64 = 50;
const FTS_MERGE_EVERY_N_WRITES: u64 = 1000;
const DEFAULT_JOURNAL_SIZE_LIMIT: i64 = 67_108_864; // 64 MiB
const AUTO_VACUUM_MIN_FREELIST_RATIO: f64 = 0.25;

/// Session summary row projected from `sessions`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: String,
    pub source: String,
    pub created_source: Option<String>,
    pub user_id: Option<String>,
    pub session_key: Option<String>,
    pub model: Option<String>,
    pub parent_session_id: Option<String>,
    pub started_at: f64,
    pub ended_at: Option<f64>,
    pub end_reason: Option<String>,
    pub title: Option<String>,
    pub message_count: i64,
    pub tool_call_count: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub archived: bool,
    pub pinned: bool,
}

/// Search hit returned by `SessionDb::search_messages`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub message_id: i64,
    pub session_id: String,
    pub role: String,
    pub content: String,
    pub tool_name: Option<String>,
    pub timestamp: f64,
    pub rank: f64,
}

/// Primary SQLite persistence store (`state.db`).
pub struct SessionDb {
    path: PathBuf,
    writer: Mutex<Connection>,
    write_counter: AtomicU64,
    wal_enabled: bool,
}

impl SessionDb {
    /// Open (or create) a `state.db` at `path` with full v35 schema + FTS5 v3 initialization.
    pub fn open(path: impl Into<PathBuf>, config: &DatabaseConfig) -> MemoryResult<Self> {
        let path = path.into();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let conn = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;

        conn.busy_timeout(Duration::from_secs(1))?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;

        // Apply WAL with automatic fallback to DELETE on incompatible filesystems.
        let want_wal = !config.journal_mode.eq_ignore_ascii_case("delete");
        let wal_enabled = if want_wal {
            match conn.query_row("PRAGMA journal_mode = WAL;", [], |r| r.get::<_, String>(0)) {
                Ok(mode) if mode.eq_ignore_ascii_case("wal") => true,
                _ => {
                    let _ = conn.execute_batch("PRAGMA journal_mode = DELETE;");
                    false
                }
            }
        } else {
            let _ = conn.execute_batch("PRAGMA journal_mode = DELETE;");
            false
        };

        // Companion pragmas matching sqlite_support.py
        let journal_limit = config
            .journal_size_limit
            .unwrap_or(DEFAULT_JOURNAL_SIZE_LIMIT);
        let _ = conn.execute_batch(&format!("PRAGMA journal_size_limit = {journal_limit};"));
        if let Some(auto_cp) = config.wal_autocheckpoint {
            let _ = conn.execute_batch(&format!("PRAGMA wal_autocheckpoint = {auto_cp};"));
        }
        if let Some(cache_size) = config.cache_size {
            let _ = conn.execute_batch(&format!("PRAGMA cache_size = {cache_size};"));
        }
        if let Some(mmap_size) = config.mmap_size {
            let _ = conn.execute_batch(&format!("PRAGMA mmap_size = {mmap_size};"));
        }
        if let Some(ref sync_mode) = config.synchronous {
            let safe_sync = if cfg!(target_os = "macos")
                && matches!(
                    sync_mode.to_ascii_uppercase().as_str(),
                    "OFF" | "NORMAL" | "0" | "1"
                ) {
                "FULL"
            } else {
                sync_mode.as_str()
            };
            let _ = conn.execute_batch(&format!("PRAGMA synchronous = {safe_sync};"));
        } else if cfg!(target_os = "macos") {
            let _ =
                conn.execute_batch("PRAGMA checkpoint_fullfsync = 1; PRAGMA synchronous = FULL;");
        }

        // Stamp application_id (31-bit non-zero token) if unset.
        let app_id: i32 = conn.query_row("PRAGMA application_id;", [], |r| r.get(0))?;
        if app_id == 0 {
            let token: i32 = (rand::rng().random::<u32>() & 0x7FFF_FFFF).max(1) as i32;
            let _ = conn.execute_batch(&format!("PRAGMA application_id = {token};"));
        }

        // Apply declarative v35 schema + FTS5 v3 idempotently.
        initialize_schema(&conn)?;

        Ok(Self {
            path,
            writer: Mutex::new(conn),
            write_counter: AtomicU64::new(0),
            wal_enabled,
        })
    }

    /// Open an in-memory `state.db` for fast unit/golden tests.
    pub fn open_in_memory() -> MemoryResult<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        initialize_schema(&conn)?;
        Ok(Self {
            path: PathBuf::from(":memory:"),
            writer: Mutex::new(conn),
            write_counter: AtomicU64::new(0),
            wal_enabled: false,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Execute a write closure inside an explicit `BEGIN IMMEDIATE` transaction
    /// with jittered busy-retry (`_holder.py`), periodic PASSIVE WAL checkpoint
    /// (every 50 writes), and incremental FTS merge (every 1000 writes).
    pub fn with_write_tx<F, T>(&self, f: F) -> MemoryResult<T>
    where
        F: Fn(&Connection) -> MemoryResult<T>,
    {
        let start = Instant::now();
        let conn = self.writer.lock();

        let result = loop {
            match conn.execute_batch("BEGIN IMMEDIATE;") {
                Ok(()) => match f(&conn) {
                    Ok(val) => {
                        conn.execute_batch("COMMIT;")?;
                        break Ok(val);
                    }
                    Err(e) => {
                        let _ = conn.execute_batch("ROLLBACK;");
                        break Err(e);
                    }
                },
                Err(rusqlite::Error::SqliteFailure(err, _))
                    if matches!(
                        err.code,
                        rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                    ) =>
                {
                    if start.elapsed() >= WRITE_PATIENCE_DEFAULT {
                        break Err(MemoryError::LockTimeout(format!(
                            "BEGIN IMMEDIATE timed out after {:?}",
                            WRITE_PATIENCE_DEFAULT
                        )));
                    }
                    let jitter_ms = rand::rng().random_range(5..=40);
                    std::thread::sleep(Duration::from_millis(jitter_ms));
                }
                Err(e) => break Err(MemoryError::Sqlite(e)),
            }
        }?;

        let count = self.write_counter.fetch_add(1, Ordering::Relaxed) + 1;
        if self.wal_enabled && count.is_multiple_of(CHECKPOINT_EVERY_N_WRITES) {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
        }
        if count.is_multiple_of(FTS_MERGE_EVERY_N_WRITES) {
            let _ = conn.execute_batch("INSERT INTO messages_fts(messages_fts) VALUES('merge');");
        }

        Ok(result)
    }

    /// Execute a read-only query under the connection lock.
    pub fn with_read<F, T>(&self, f: F) -> MemoryResult<T>
    where
        F: FnOnce(&Connection) -> MemoryResult<T>,
    {
        let conn = self.writer.lock();
        f(&conn)
    }

    pub fn schema_version(&self) -> MemoryResult<i64> {
        self.with_read(|conn| {
            let v: i64 = conn.query_row("SELECT version FROM schema_version LIMIT 1", [], |r| {
                r.get(0)
            })?;
            Ok(v)
        })
    }

    pub fn get_meta(&self, key: &str) -> MemoryResult<Option<String>> {
        self.with_read(|conn| {
            Ok(conn
                .query_row(
                    "SELECT value FROM state_meta WHERE key = ?1",
                    params![key],
                    |r| r.get(0),
                )
                .optional()?)
        })
    }

    pub fn set_meta(&self, key: &str, value: &str) -> MemoryResult<()> {
        self.with_write_tx(|conn| {
            conn.execute(
                "INSERT INTO state_meta(key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
            Ok(())
        })
    }

    /// Create a new session row (deduplicating `system_prompt` into `system_prompts`).
    #[allow(clippy::too_many_arguments)]
    pub fn create_session(
        &self,
        id: &str,
        source: &str,
        created_source: Option<&str>,
        user_id: Option<&str>,
        session_key: Option<&str>,
        model: Option<&str>,
        system_prompt: Option<&str>,
        parent_session_id: Option<&str>,
    ) -> MemoryResult<()> {
        let now = unix_now();
        self.with_write_tx(|conn| {
            let prompt_hash = if let Some(sp) = system_prompt {
                let h = hex::encode(Sha256::digest(sp.as_bytes()));
                conn.execute(
                    "INSERT OR IGNORE INTO system_prompts(hash, prompt) VALUES (?1, ?2)",
                    params![h, sp],
                )?;
                Some(h)
            } else {
                None
            };
            conn.execute(
                "INSERT OR IGNORE INTO sessions(
                    id, source, created_source, user_id, session_key, model,
                    system_prompt_hash, parent_session_id, started_at, last_activity_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
                params![
                    id,
                    source,
                    created_source,
                    user_id,
                    session_key,
                    model,
                    prompt_hash,
                    parent_session_id,
                    now
                ],
            )?;
            Ok(())
        })
    }

    pub fn get_session(&self, id: &str) -> MemoryResult<Option<SessionRecord>> {
        self.with_read(|conn| {
            Ok(conn
                .query_row(
                    "SELECT id, source, created_source, user_id, session_key, model,
                            parent_session_id, started_at, ended_at, end_reason, title,
                            message_count, tool_call_count, input_tokens, output_tokens,
                            archived, pinned
                     FROM sessions WHERE id = ?1",
                    params![id],
                    row_to_session,
                )
                .optional()?)
        })
    }

    pub fn list_sessions(
        &self,
        limit: usize,
        include_archived: bool,
    ) -> MemoryResult<Vec<SessionRecord>> {
        self.with_read(|conn| {
            let sql = if include_archived {
                "SELECT id, source, created_source, user_id, session_key, model,
                        parent_session_id, started_at, ended_at, end_reason, title,
                        message_count, tool_call_count, input_tokens, output_tokens,
                        archived, pinned
                 FROM sessions
                 ORDER BY COALESCE(last_activity_at, started_at) DESC
                 LIMIT ?1"
            } else {
                "SELECT id, source, created_source, user_id, session_key, model,
                        parent_session_id, started_at, ended_at, end_reason, title,
                        message_count, tool_call_count, input_tokens, output_tokens,
                        archived, pinned
                 FROM sessions
                 WHERE archived = 0 AND hidden = 0
                 ORDER BY COALESCE(last_activity_at, started_at) DESC
                 LIMIT ?1"
            };
            let mut stmt = conn.prepare(sql)?;
            let rows = stmt
                .query_map(params![limit as i64], row_to_session)?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    pub fn end_session(&self, id: &str, reason: &str) -> MemoryResult<()> {
        let now = unix_now();
        self.with_write_tx(|conn| {
            conn.execute(
                "UPDATE sessions SET ended_at = ?2, end_reason = ?3, last_activity_at = ?2 WHERE id = ?1",
                params![id, now, reason],
            )?;
            Ok(())
        })
    }

    /// Soft-delete / archive a session so it no longer appears in active session listings.
    pub fn archive_session(&self, id: &str) -> MemoryResult<bool> {
        let now = unix_now();
        self.with_write_tx(|conn| {
            let changed = conn.execute(
                "UPDATE sessions SET archived = 1, hidden = 1, ended_at = COALESCE(ended_at, ?2), last_activity_at = ?2 WHERE id = ?1",
                params![id, now],
            )?;
            Ok(changed > 0)
        })
    }

    /// Append a canonical `Message` to `messages` and bump `sessions.message_count`.
    pub fn append_message(&self, session_id: &str, msg: &Message) -> MemoryResult<i64> {
        let now = unix_now();
        let content_str = msg.content.as_ref().map(MessageContent::as_text);
        let tool_calls_json = msg
            .tool_calls
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let reasoning_details_json = msg
            .reasoning_details
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let codex_reasoning_json = msg
            .codex_reasoning_items
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let finish_reason_str = msg.finish_reason.map(FinishReason::as_str);
        let tc_delta = msg.tool_calls.as_ref().map_or(0i64, |v| v.len() as i64);

        self.with_write_tx(|conn| {
            conn.execute(
                "INSERT INTO messages(
                    session_id, role, content, tool_call_id, tool_calls, tool_name,
                    timestamp, finish_reason, reasoning, reasoning_content,
                    reasoning_details, codex_reasoning_items, _compressed_summary, message_uid
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    session_id,
                    msg.role.as_str(),
                    content_str,
                    msg.tool_call_id,
                    tool_calls_json,
                    msg.tool_name,
                    now,
                    finish_reason_str,
                    msg.reasoning,
                    msg.reasoning_content,
                    reasoning_details_json,
                    codex_reasoning_json,
                    i64::from(msg.compressed_summary),
                    msg.message_uid,
                ],
            )?;
            let row_id = conn.last_insert_rowid();
            conn.execute(
                "UPDATE sessions
                 SET message_count = message_count + 1,
                     tool_call_count = tool_call_count + ?2,
                     last_activity_at = ?3
                 WHERE id = ?1",
                params![session_id, tc_delta, now],
            )?;
            Ok(row_id)
        })
    }

    /// Retrieve active messages for `session_id` ordered by `id ASC`.
    pub fn get_messages(&self, session_id: &str) -> MemoryResult<Vec<Message>> {
        self.with_read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT role, content, tool_call_id, tool_calls, tool_name,
                        finish_reason, reasoning, reasoning_content,
                        reasoning_details, codex_reasoning_items,
                        _compressed_summary, message_uid
                 FROM messages
                 WHERE session_id = ?1 AND active = 1
                 ORDER BY id ASC",
            )?;
            let rows = stmt
                .query_map(params![session_id], |r| {
                    let role_str: String = r.get(0)?;
                    let role = match role_str.as_str() {
                        "system" => Role::System,
                        "developer" => Role::Developer,
                        "user" => Role::User,
                        "assistant" => Role::Assistant,
                        "tool" => Role::Tool,
                        _ => Role::User,
                    };
                    let content: Option<String> = r.get(1)?;
                    let tool_call_id: Option<String> = r.get(2)?;
                    let tool_calls_raw: Option<String> = r.get(3)?;
                    let tool_name: Option<String> = r.get(4)?;
                    let finish_raw: Option<String> = r.get(5)?;
                    let reasoning: Option<String> = r.get(6)?;
                    let reasoning_content: Option<String> = r.get(7)?;
                    let reasoning_details_raw: Option<String> = r.get(8)?;
                    let codex_reasoning_raw: Option<String> = r.get(9)?;
                    let compressed_summary: i64 = r.get(10)?;
                    let message_uid: Option<String> = r.get(11)?;

                    let mut msg = Message::assistant("");
                    msg.role = role;
                    msg.content = content.map(MessageContent::Text);
                    msg.tool_call_id = tool_call_id;
                    msg.tool_name = tool_name;
                    msg.tool_calls = tool_calls_raw
                        .as_deref()
                        .and_then(|s| serde_json::from_str(s).ok());
                    msg.finish_reason = finish_raw.as_deref().map(|s| match s {
                        "tool_calls" => FinishReason::ToolCalls,
                        "length" => FinishReason::Length,
                        "content_filter" => FinishReason::ContentFilter,
                        "incomplete" => FinishReason::Incomplete,
                        _ => FinishReason::Stop,
                    });
                    msg.reasoning = reasoning;
                    msg.reasoning_content = reasoning_content;
                    msg.reasoning_details = reasoning_details_raw
                        .as_deref()
                        .and_then(|s| serde_json::from_str(s).ok());
                    msg.codex_reasoning_items = codex_reasoning_raw
                        .as_deref()
                        .and_then(|s| serde_json::from_str(s).ok());
                    msg.compressed_summary = compressed_summary != 0;
                    msg.message_uid = message_uid;
                    Ok(msg)
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    /// Search past messages using FTS5 (`messages_fts`) with automatic trigram fallback
    /// (`messages_fts_trigram`) for CJK / substring queries.
    pub fn search_messages(&self, query: &str, limit: usize) -> MemoryResult<Vec<SearchHit>> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let escaped = format!("\"{}\"", trimmed.replace('"', "\"\""));

        self.with_read(|conn| {
            // Try base FTS5 word index first.
            let mut stmt = conn.prepare(
                "SELECT m.id, m.session_id, m.role, COALESCE(m.content, ''), m.tool_name, m.timestamp, bm25(messages_fts) AS rank
                 FROM messages_fts
                 JOIN messages AS m ON m.id = messages_fts.rowid
                 WHERE messages_fts MATCH ?1 AND m.role <> 'tool'
                 ORDER BY rank ASC
                 LIMIT ?2",
            )?;
            let mut hits = stmt
                .query_map(params![escaped, limit as i64], |r| {
                    Ok(SearchHit {
                        message_id: r.get(0)?,
                        session_id: r.get(1)?,
                        role: r.get(2)?,
                        content: r.get(3)?,
                        tool_name: r.get(4)?,
                        timestamp: r.get(5)?,
                        rank: r.get(6)?,
                    })
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;

            // Fallback to trigram index for CJK / substring queries (>= 3 chars) when base returned empty.
            if hits.is_empty() && trimmed.chars().count() >= 3 {
                let mut tstmt = conn.prepare(
                    "SELECT m.id, m.session_id, m.role, COALESCE(m.content, ''), m.tool_name, m.timestamp, bm25(messages_fts_trigram) AS rank
                     FROM messages_fts_trigram
                     JOIN messages AS m ON m.id = messages_fts_trigram.rowid
                     WHERE messages_fts_trigram MATCH ?1
                     ORDER BY rank ASC
                     LIMIT ?2",
                )?;
                hits = tstmt
                    .query_map(params![escaped, limit as i64], |r| {
                        Ok(SearchHit {
                            message_id: r.get(0)?,
                            session_id: r.get(1)?,
                            role: r.get(2)?,
                            content: r.get(3)?,
                            tool_name: r.get(4)?,
                            timestamp: r.get(5)?,
                            rank: r.get(6)?,
                        })
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
            }

            Ok(hits)
        })
    }

    /// Record token usage on both `sessions` and `session_model_usage`.
    pub fn record_usage(
        &self,
        session_id: &str,
        model: &str,
        provider: &str,
        usage: &TokenUsage,
    ) -> MemoryResult<()> {
        let now = unix_now();
        self.with_write_tx(|conn| {
            conn.execute(
                "UPDATE sessions
                 SET input_tokens = input_tokens + ?2,
                     output_tokens = output_tokens + ?3,
                     cache_read_tokens = cache_read_tokens + ?4,
                     cache_write_tokens = cache_write_tokens + ?5,
                     reasoning_tokens = reasoning_tokens + ?6,
                     api_call_count = api_call_count + 1
                 WHERE id = ?1",
                params![
                    session_id,
                    usage.input_tokens as i64,
                    usage.output_tokens as i64,
                    usage.cache_read_tokens as i64,
                    usage.cache_write_tokens as i64,
                    usage.reasoning_tokens as i64,
                ],
            )?;
            conn.execute(
                "INSERT INTO session_model_usage(
                    session_id, model, billing_provider, api_call_count,
                    input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
                    reasoning_tokens, first_seen, last_seen
                 ) VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?7, ?8, ?9, ?9)
                 ON CONFLICT(session_id, model, billing_provider, billing_base_url, billing_mode, task)
                 DO UPDATE SET
                    api_call_count = api_call_count + 1,
                    input_tokens = input_tokens + excluded.input_tokens,
                    output_tokens = output_tokens + excluded.output_tokens,
                    cache_read_tokens = cache_read_tokens + excluded.cache_read_tokens,
                    cache_write_tokens = cache_write_tokens + excluded.cache_write_tokens,
                    reasoning_tokens = reasoning_tokens + excluded.reasoning_tokens,
                    last_seen = excluded.last_seen",
                params![
                    session_id,
                    model,
                    provider,
                    usage.input_tokens as i64,
                    usage.output_tokens as i64,
                    usage.cache_read_tokens as i64,
                    usage.cache_write_tokens as i64,
                    usage.reasoning_tokens as i64,
                    now,
                ],
            )?;
            Ok(())
        })
    }

    /// Remove expired turn leases and leases held by dead `hermes-rs-<pid>` processes.
    pub fn cleanup_stale_turn_leases(&self) -> MemoryResult<usize> {
        let now = unix_now();
        self.with_write_tx(|conn| {
            let mut removed = conn.execute(
                "DELETE FROM session_turn_leases WHERE expires_at <= ?1",
                params![now],
            )?;
            let mut stmt =
                conn.prepare("SELECT conversation_id, holder FROM session_turn_leases")?;
            let rows: Vec<(String, String)> = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            drop(stmt);

            for (conv_id, holder) in rows {
                if let Some(pid_str) = holder.strip_prefix("hermes-rs-")
                    && let Ok(pid) = pid_str.parse::<u32>()
                    && pid != std::process::id()
                    && !hermes_os::is_pid_alive(pid)
                {
                    removed += conn.execute(
                        "DELETE FROM session_turn_leases WHERE conversation_id = ?1 AND holder = ?2",
                        params![conv_id, holder],
                    )?;
                }
            }
            Ok(removed)
        })
    }

    /// Acquire a durable cross-process turn lease (`session_turn_leases`).
    pub fn acquire_turn_lease(
        &self,
        conversation_id: &str,
        holder: &str,
        ttl: Duration,
    ) -> MemoryResult<bool> {
        let _ = self.cleanup_stale_turn_leases();
        let now = unix_now();
        let expires_at = now + ttl.as_secs_f64();
        self.with_write_tx(|conn| {
            conn.execute(
                "DELETE FROM session_turn_leases WHERE conversation_id = ?1 AND expires_at <= ?2",
                params![conversation_id, now],
            )?;
            let changed = conn.execute(
                "INSERT OR IGNORE INTO session_turn_leases(conversation_id, holder, acquired_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![conversation_id, holder, now, expires_at],
            )?;
            Ok(changed > 0)
        })
    }

    pub fn release_turn_lease(&self, conversation_id: &str, holder: &str) -> MemoryResult<()> {
        self.with_write_tx(|conn| {
            conn.execute(
                "DELETE FROM session_turn_leases WHERE conversation_id = ?1 AND holder = ?2",
                params![conversation_id, holder],
            )?;
            Ok(())
        })
    }

    /// Monotonically increment conversation generation for a `(source, session_key)` peer
    /// (never GC'd — prevents prompt-cache affinity ABA).
    pub fn bump_conversation_generation(
        &self,
        source: &str,
        session_key: &str,
    ) -> MemoryResult<i64> {
        self.with_write_tx(|conn| {
            conn.execute(
                "INSERT INTO conversation_generations(source, session_key, generation)
                 VALUES (?1, ?2, 1)
                 ON CONFLICT(source, session_key)
                 DO UPDATE SET generation = generation + 1",
                params![source, session_key],
            )?;
            let generation: i64 = conn.query_row(
                "SELECT generation FROM conversation_generations WHERE source = ?1 AND session_key = ?2",
                params![source, session_key],
                |r| r.get(0),
            )?;
            Ok(generation)
        })
    }

    /// Auto-archive idle unpinned sessions (`session_retention.py::run_auto_archive`, default 3d).
    pub fn run_auto_archive(&self, idle_days: f64) -> MemoryResult<usize> {
        let cutoff = unix_now() - idle_days * 86_400.0;
        self.with_write_tx(|conn| {
            let changed = conn.execute(
                "UPDATE sessions
                 SET archived = 1, auto_archived = 1
                 WHERE archived = 0 AND pinned = 0
                   AND COALESCE(last_activity_at, started_at) < ?1",
                params![cutoff],
            )?;
            Ok(changed)
        })
    }

    /// Prune expired archived unpinned sessions and run `VACUUM` if freelist ratio >= 0.25.
    pub fn run_auto_prune_and_vacuum(&self, retention_days: f64) -> MemoryResult<usize> {
        let cutoff = unix_now() - retention_days * 86_400.0;
        let pruned = self.with_write_tx(|conn| {
            conn.execute(
                "DELETE FROM messages WHERE session_id IN (
                    SELECT id FROM sessions
                    WHERE archived = 1 AND pinned = 0
                      AND COALESCE(last_activity_at, started_at) < ?1
                      AND NOT EXISTS (SELECT 1 FROM session_admissions WHERE target_session_id = sessions.id)
                      AND NOT EXISTS (SELECT 1 FROM worker_executions WHERE session_id = sessions.id)
                )",
                params![cutoff],
            )?;
            let deleted = conn.execute(
                "DELETE FROM sessions
                 WHERE archived = 1 AND pinned = 0
                   AND COALESCE(last_activity_at, started_at) < ?1
                   AND NOT EXISTS (SELECT 1 FROM session_admissions WHERE target_session_id = sessions.id)
                   AND NOT EXISTS (SELECT 1 FROM worker_executions WHERE session_id = sessions.id)",
                params![cutoff],
            )?;
            Ok(deleted)
        })?;

        if pruned > 0 {
            let conn = self.writer.lock();
            let page_count: i64 = conn.query_row("PRAGMA page_count;", [], |r| r.get(0))?;
            let freelist_count: i64 = conn.query_row("PRAGMA freelist_count;", [], |r| r.get(0))?;
            if page_count > 0
                && (freelist_count as f64 / page_count as f64) >= AUTO_VACUUM_MIN_FREELIST_RATIO
            {
                let _ = conn.execute_batch("VACUUM;");
            }
        }
        Ok(pruned)
    }

    /// Run SQLite FTS5 `integrity-check` on both `messages_fts` and `messages_fts_trigram`.
    pub fn verify_fts_integrity(&self) -> MemoryResult<()> {
        self.with_write_tx(|conn| {
            conn.execute_batch(
                "INSERT INTO messages_fts(messages_fts) VALUES('integrity-check');
                 INSERT INTO messages_fts_trigram(messages_fts_trigram) VALUES('integrity-check');",
            )?;
            Ok(())
        })
    }
}

fn initialize_schema(conn: &Connection) -> MemoryResult<()> {
    conn.execute_batch(SCHEMA_SQL)?;
    conn.execute_batch(STATE_META_INDEXES_SQL)?;
    conn.execute_batch(SESSIONS_LIST_REVISION_SQL)?;
    conn.execute_batch(DEFERRED_INDEX_SQL)?;
    conn.execute_batch(FTS_SQL)?;
    conn.execute_batch(FTS_TRIGRAM_SQL)?;

    let has_version: i64 =
        conn.query_row("SELECT COUNT(*) FROM schema_version", [], |r| r.get(0))?;
    if has_version == 0 {
        conn.execute(
            "INSERT INTO schema_version(version) VALUES (?1)",
            params![SCHEMA_VERSION],
        )?;
    } else {
        conn.execute(
            "UPDATE schema_version SET version = ?1 WHERE version < ?1",
            params![SCHEMA_VERSION],
        )?;
    }

    conn.execute(
        "INSERT INTO state_meta(key, value) VALUES ('fts_storage_version', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![FTS_STORAGE_VERSION.to_string()],
    )?;
    Ok(())
}

fn row_to_session(r: &rusqlite::Row<'_>) -> rusqlite::Result<SessionRecord> {
    Ok(SessionRecord {
        id: r.get(0)?,
        source: r.get(1)?,
        created_source: r.get(2)?,
        user_id: r.get(3)?,
        session_key: r.get(4)?,
        model: r.get(5)?,
        parent_session_id: r.get(6)?,
        started_at: r.get(7)?,
        ended_at: r.get(8)?,
        end_reason: r.get(9)?,
        title: r.get(10)?,
        message_count: r.get(11)?,
        tool_call_count: r.get(12)?,
        input_tokens: r.get(13)?,
        output_tokens: r.get(14)?,
        archived: r.get::<_, i64>(15)? != 0,
        pinned: r.get::<_, i64>(16)? != 0,
    })
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}
