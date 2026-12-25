//! Native OS process-tree sandbox (Windows Job Objects / POSIX process groups),
//! cross-OS background service manager, and system tray controller (`hermes-os`, Fase 15).

pub mod sandbox;
pub mod service;
pub mod tray;

use thiserror::Error;

/// Top-level error type for `hermes-os`.
#[derive(Debug, Error)]
pub enum OsError {
    #[error("OS sandbox error: {0}")]
    Sandbox(String),

    #[error("service manager error: {0}")]
    Service(String),

    #[error("system tray error: {0}")]
    Tray(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub type OsResult<T> = std::result::Result<T, OsError>;

pub use sandbox::{ProcessSandboxGuard, SandboxLimits, is_pid_alive};
pub use service::{
    ServiceActionReport, ServiceDescriptor, ServiceManager, ServicePlatform, ServiceSpec,
};
pub use tray::{
    HeadlessTrayBackend, TrayAction, TrayBackend, TrayController, TrayMenuItem, TrayState,
    TrayStatus,
};
