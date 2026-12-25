//! Persistence, curated file memory, pluggable `MemoryProvider`, `agentskills.io`
//! skill loader/manager/hub, and background review / curator for `hermes-rs`.

pub mod budget;
pub mod curator;
pub mod files;
pub mod fs_utils;
pub mod provider;
pub mod replay;
pub mod semantic;
pub mod session_rules_ext;
pub mod skills;
pub mod sqlite;

use thiserror::Error;

/// Top-level error type for `hermes-memory`.
#[derive(Debug, Error)]
pub enum MemoryError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("YAML error: {0}")]
    Yaml(#[from] serde_yml::Error),

    #[error("memory validation error ({failure_class}): {message}")]
    Validation {
        failure_class: String,
        message: String,
    },

    #[error("skill error: {0}")]
    Skill(String),

    #[error("storage lock timeout: {0}")]
    LockTimeout(String),
}

pub type MemoryResult<T> = std::result::Result<T, MemoryError>;
