//! `hermes-desktop` — Pure Rust GPU Native Desktop App for Hermes Workspace.
//!
//! Headless-safe core modules (`files_core`, `kanban_core`, `markdown`, `prefs`) are always
//! compiled on every platform (including Linux ARM64 headless servers) so they can be tested
//! without a display server. Native GPU UI modules (`app`, `backend`, `theme`, `toast`, `views`)
//! are compiled on Windows, macOS, or Linux with `--features linux-gui`.

pub mod files_core;
pub mod kanban_core;
pub mod markdown;
pub mod prefs;

#[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]
pub mod app;
#[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]
pub mod backend;
#[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]
pub mod clipboard;
#[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]
pub mod theme;
#[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]
pub mod toast;
#[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]
pub mod views;
