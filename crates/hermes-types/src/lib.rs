//! Shared domain types, configuration, path resolution, pure session rules,
//! secret redaction, secret storage contracts, and dependency-inversion traits
//! for `hermes-rs`.

pub mod config;
pub mod constants;
pub mod paths;
pub mod redaction;
pub mod secrets;
pub mod session_rules;
pub mod traits;
pub mod wire;

use thiserror::Error;

/// Top-level error type for `hermes-types` operations.
#[derive(Debug, Error)]
pub enum HermesError {
    #[error("configuration error: {0}")]
    Config(String),

    #[error("path/profile error: {0}")]
    Path(String),

    #[error("secret error: {0}")]
    Secret(#[from] secrets::SecretError),

    #[error("validation error: {0}")]
    Validation(String),

    #[error("tool error ({tool}): {message}")]
    Tool { tool: String, message: String },

    #[error("provider error ({provider}): {message}")]
    Provider { provider: String, message: String },

    #[error("approval denied: {0}")]
    ApprovalDenied(String),

    #[error("operation cancelled: {0}")]
    Cancelled(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("YAML serialization error: {0}")]
    Yaml(#[from] serde_yml::Error),
}

pub type Result<T> = std::result::Result<T, HermesError>;
