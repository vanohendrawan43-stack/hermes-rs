//! Headless-safe System Tray Controller (`tray.rs`, Fase 15).
//!
//! Defines `TrayState`, `TrayAction`, `TrayMenuItem`, `TrayBackend`, and `HeadlessTrayBackend`
//! so the tray state machine is 100% testable without a GUI display server.

use std::collections::VecDeque;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::OsResult;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrayStatus {
    Running,
    Stopped,
    Paused,
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrayAction {
    OpenDashboard,
    ToggleGateway,
    RefreshStatus,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayMenuItem {
    pub id: String,
    pub label: String,
    pub action: TrayAction,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayState {
    pub status: TrayStatus,
    pub dashboard_url: String,
    pub active_sessions: usize,
    pub tooltip: String,
    pub menu: Vec<TrayMenuItem>,
}

impl TrayState {
    pub fn new(
        status: TrayStatus,
        dashboard_url: impl Into<String>,
        active_sessions: usize,
    ) -> Self {
        let dashboard_url = dashboard_url.into();
        let (status_label, toggle_label) = match &status {
            TrayStatus::Running => ("Running", "Stop Gateway"),
            TrayStatus::Stopped => ("Stopped", "Start Gateway"),
            TrayStatus::Paused => ("Paused", "Resume Gateway"),
            TrayStatus::Error(_) => ("Error", "Restart Gateway"),
        };
        let tooltip =
            format!("Hermes Gateway — {status_label} ({active_sessions} active sessions)");
        let menu = vec![
            TrayMenuItem {
                id: "open_dashboard".to_string(),
                label: format!("Open Dashboard ({dashboard_url})"),
                action: TrayAction::OpenDashboard,
                enabled: matches!(status, TrayStatus::Running | TrayStatus::Paused),
            },
            TrayMenuItem {
                id: "toggle_gateway".to_string(),
                label: toggle_label.to_string(),
                action: TrayAction::ToggleGateway,
                enabled: true,
            },
            TrayMenuItem {
                id: "refresh".to_string(),
                label: "Refresh Status".to_string(),
                action: TrayAction::RefreshStatus,
                enabled: true,
            },
            TrayMenuItem {
                id: "quit".to_string(),
                label: "Quit Hermes".to_string(),
                action: TrayAction::Quit,
                enabled: true,
            },
        ];
        Self {
            status,
            dashboard_url,
            active_sessions,
            tooltip,
            menu,
        }
    }
}

/// Pluggable tray UI backend trait.
pub trait TrayBackend: Send + Sync {
    fn apply_state(&self, state: &TrayState) -> OsResult<()>;
    fn poll_action(&self) -> Option<TrayAction>;
}

/// Deterministic in-memory tray backend for headless servers, CI, and integration tests.
#[derive(Default)]
pub struct HeadlessTrayBackend {
    applied: Mutex<Vec<TrayState>>,
    pending_actions: Mutex<VecDeque<TrayAction>>,
}

impl HeadlessTrayBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_action(&self, action: TrayAction) {
        self.pending_actions.lock().push_back(action);
    }

    pub fn history(&self) -> Vec<TrayState> {
        self.applied.lock().clone()
    }
}

impl TrayBackend for HeadlessTrayBackend {
    fn apply_state(&self, state: &TrayState) -> OsResult<()> {
        self.applied.lock().push(state.clone());
        Ok(())
    }

    fn poll_action(&self) -> Option<TrayAction> {
        self.pending_actions.lock().pop_front()
    }
}

/// Stateful controller coordinating `TrayState` transitions and `TrayBackend` updates.
pub struct TrayController<B: TrayBackend> {
    backend: B,
    state: TrayState,
    should_quit: bool,
}

impl<B: TrayBackend> TrayController<B> {
    pub fn new(backend: B, dashboard_url: impl Into<String>) -> OsResult<Self> {
        let state = TrayState::new(TrayStatus::Stopped, dashboard_url, 0);
        backend.apply_state(&state)?;
        Ok(Self {
            backend,
            state,
            should_quit: false,
        })
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn state(&self) -> &TrayState {
        &self.state
    }

    pub fn should_quit(&self) -> bool {
        self.should_quit
    }

    pub fn update_status(&mut self, status: TrayStatus, active_sessions: usize) -> OsResult<()> {
        self.state = TrayState::new(status, self.state.dashboard_url.clone(), active_sessions);
        self.backend.apply_state(&self.state)
    }

    /// Poll one pending action from the backend and apply its state transition.
    pub fn step(&mut self) -> OsResult<Option<TrayAction>> {
        let Some(action) = self.backend.poll_action() else {
            return Ok(None);
        };
        match action {
            TrayAction::ToggleGateway => {
                let next = match self.state.status {
                    TrayStatus::Running => TrayStatus::Stopped,
                    _ => TrayStatus::Running,
                };
                self.update_status(next, self.state.active_sessions)?;
            }
            TrayAction::RefreshStatus => {
                self.backend.apply_state(&self.state)?;
            }
            TrayAction::OpenDashboard => {}
            TrayAction::Quit => {
                self.should_quit = true;
            }
        }
        Ok(Some(action))
    }
}
