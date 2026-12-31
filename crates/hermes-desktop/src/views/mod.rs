//! Modular `egui` views for all 10 `hermes-desktop` tabs + fixed left sidebar.

#![cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]

pub mod chat;
pub mod files;
pub mod kanban;
pub mod memory_skills;
pub mod ops;
pub mod sidebar;
