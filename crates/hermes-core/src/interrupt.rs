//! Cancellation-safe mid-loop interrupt, steer, redirect, and compaction commit
//! fence mirrored 1:1 from `agent/interrupt_control.py`.
//!
//! Three distinct primitives:
//! 1. `interrupt` / `hard_interrupt`: cancels the turn token + active HTTP request
//!    and propagates cancellation to child subagents.
//! 2. `steer`: buffers non-interrupting guidance (`SteerPart` with delivery receipts)
//!    drained into the conversation after the current tool round.
//! 3. `redirect`: aborts ONLY the active HTTP request token (no tool/subagent fan-out)
//!    and enqueues a steer correction so the loop retries cleanly with the new guidance.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use hermes_types::traits::SubagentRunner;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Delivery lifecycle state of a buffered `SteerPart`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteerFate {
    Pending,
    Sent,
    Consumed,
    TakenBack,
}

/// One queued steer/redirect message with its delivery receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteerPart {
    pub ticket: String,
    pub text: String,
    pub fate: SteerFate,
}

/// Fence serializing context-compaction commits against interrupts & transcript mutations.
#[derive(Debug, Default)]
pub struct CompressionCommitFence {
    lock: RwLock<()>,
}

impl CompressionCommitFence {
    pub fn new() -> Self {
        Self::default()
    }

    /// Acquire shared read access for normal turn/interrupt checks.
    pub async fn read(&self) -> RwLockReadGuard<'_, ()> {
        self.lock.read().await
    }

    /// Acquire exclusive write access while committing compacted messages to `SessionDB`.
    pub async fn write(&self) -> RwLockWriteGuard<'_, ()> {
        self.lock.write().await
    }
}

/// Cancellation-safe controller shared between the agent loop and external callers (UI/gateway).
pub struct InterruptController {
    parent_token: Mutex<Option<CancellationToken>>,
    turn_token: Mutex<CancellationToken>,
    request_token: Mutex<CancellationToken>,
    hard_cancelled: AtomicBool,
    interrupt_reason: Mutex<Option<String>>,
    pending_steers: Mutex<Vec<SteerPart>>,
    fence: Arc<CompressionCommitFence>,
    subagent_runner: Mutex<Option<Arc<dyn SubagentRunner>>>,
    session_id: Mutex<String>,
}

impl Default for InterruptController {
    fn default() -> Self {
        Self::new(String::new())
    }
}

impl InterruptController {
    pub fn new(session_id: impl Into<String>) -> Self {
        let turn_token = CancellationToken::new();
        let request_token = turn_token.child_token();
        Self {
            parent_token: Mutex::new(None),
            turn_token: Mutex::new(turn_token),
            request_token: Mutex::new(request_token),
            hard_cancelled: AtomicBool::new(false),
            interrupt_reason: Mutex::new(None),
            pending_steers: Mutex::new(Vec::new()),
            fence: Arc::new(CompressionCommitFence::new()),
            subagent_runner: Mutex::new(None),
            session_id: Mutex::new(session_id.into()),
        }
    }

    /// Attach a parent `CancellationToken` (e.g. from a parent subagent) so `begin_turn()`
    /// inherits cancellation even if the parent was already cancelled before `begin_turn()`.
    pub fn attach_parent_token(&self, parent: CancellationToken) {
        let child = parent.child_token();
        let req = child.child_token();
        *self.parent_token.lock() = Some(parent);
        *self.turn_token.lock() = child;
        *self.request_token.lock() = req;
    }

    pub fn set_subagent_runner(&self, runner: Arc<dyn SubagentRunner>) {
        *self.subagent_runner.lock() = Some(runner);
    }

    pub fn fence(&self) -> Arc<CompressionCommitFence> {
        self.fence.clone()
    }

    /// Prepare fresh tokens at the start of a new turn (inheriting `parent_token` if attached).
    pub fn begin_turn(&self, session_id: &str) -> CancellationToken {
        *self.session_id.lock() = session_id.to_owned();
        self.hard_cancelled.store(false, Ordering::SeqCst);
        *self.interrupt_reason.lock() = None;
        let fresh = match self.parent_token.lock().as_ref() {
            Some(parent) => parent.child_token(),
            None => CancellationToken::new(),
        };
        let req = fresh.child_token();
        *self.turn_token.lock() = fresh.clone();
        *self.request_token.lock() = req;
        fresh
    }

    /// Mint a fresh child `CancellationToken` for the next HTTP API request.
    pub fn begin_api_request(&self) -> CancellationToken {
        let parent = self.turn_token.lock().clone();
        let child = parent.child_token();
        *self.request_token.lock() = child.clone();
        child
    }

    pub fn turn_token(&self) -> CancellationToken {
        self.turn_token.lock().clone()
    }

    pub fn is_interrupted(&self) -> bool {
        self.turn_token.lock().is_cancelled()
    }

    pub fn interrupt_reason(&self) -> Option<String> {
        self.interrupt_reason.lock().clone()
    }

    /// Cancel the active turn (and propagate to any child subagents via `SubagentRunner`).
    pub async fn interrupt(&self, reason: Option<&str>, hard_cancel: bool) {
        let _guard = self.fence.read().await;
        if hard_cancel {
            self.hard_cancelled.store(true, Ordering::SeqCst);
        }
        *self.interrupt_reason.lock() = Some(reason.unwrap_or("user_interrupt").to_owned());
        self.turn_token.lock().cancel();

        let runner = self.subagent_runner.lock().clone();
        let sid = self.session_id.lock().clone();
        if let Some(r) = runner
            && !sid.is_empty()
        {
            r.cancel_children(&sid).await;
        }
    }

    /// Buffer non-interrupting guidance (`steer`) and return its delivery ticket.
    pub fn steer(&self, text: impl Into<String>) -> SteerPart {
        let part = SteerPart {
            ticket: format!("steer_{}", &Uuid::new_v4().simple().to_string()[..8]),
            text: text.into(),
            fate: SteerFate::Pending,
        };
        self.pending_steers.lock().push(part.clone());
        part
    }

    /// Mid-turn course correction: aborts ONLY the active HTTP API request token
    /// (without cancelling the turn or child subagents) and buffers `text` as a steer.
    pub fn redirect(&self, text: impl Into<String>) -> SteerPart {
        let part = self.steer(text);
        self.request_token.lock().cancel();
        part
    }

    /// Drain all pending steers and mark them `Sent`.
    pub fn drain_pending_steers(&self) -> Vec<SteerPart> {
        let mut guard = self.pending_steers.lock();
        let mut drained = Vec::new();
        for part in guard.iter_mut() {
            if part.fate == SteerFate::Pending {
                part.fate = SteerFate::Sent;
                drained.push(part.clone());
            }
        }
        drained
    }

    /// Reclaim undispatched steers if the turn exits before they could be sent.
    pub fn take_back_undispatched_steers(&self) -> Vec<SteerPart> {
        let mut guard = self.pending_steers.lock();
        let mut taken = Vec::new();
        for part in guard.iter_mut() {
            if part.fate == SteerFate::Pending {
                part.fate = SteerFate::TakenBack;
                taken.push(part.clone());
            }
        }
        taken
    }
}
