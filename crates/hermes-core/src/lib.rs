//! Core agent runtime (`AIAgent`), `run_conversation` loop, `finish_reason`
//! state machine, cancellation-safe `interrupt`/`steer`/`redirect`,
//! `ContextCompressor`, 3-tier system prompt builder, subagent delegation,
//! checkpoints, hooks, and Fase 4 `session_rules`.

pub mod agent;
pub mod checkpoints;
pub mod compaction;
pub mod hooks;
pub mod interrupt;
pub mod loop_runner;
pub mod prompt;
pub mod replay;
pub mod sanitize;
pub mod session_rules_core;
pub mod state_machine;
pub mod subagents;

use thiserror::Error;

/// Top-level error type for `hermes-core`.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("provider error: {0}")]
    Provider(#[from] hermes_providers::ProviderError),

    #[error("memory error: {0}")]
    Memory(#[from] hermes_memory::MemoryError),

    #[error("hermes-types error: {0}")]
    Types(#[from] hermes_types::HermesError),

    #[error("turn lease already held for conversation '{0}'")]
    LeaseBusy(String),

    #[error("iteration or wall-clock budget exceeded: {0}")]
    BudgetExceeded(String),

    #[error("turn interrupted: {0}")]
    Interrupted(String),

    #[error("subagent delegation error: {0}")]
    Delegation(String),

    #[error("checkpoint error: {0}")]
    Checkpoint(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("{0}")]
    Other(String),
}

pub type CoreResult<T> = std::result::Result<T, CoreError>;
