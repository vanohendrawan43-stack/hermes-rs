//! Pluggable `MemoryProvider` trait and `MemoryManager` with egress secret
//! scrubbing and `_StuckCallGate` circuit breaker (`agent/memory_manager.py`).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hermes_types::redaction::Redactor;
use hermes_types::wire::ToolDefinition;
use parking_lot::Mutex;
use serde_json::Value;

use crate::files::MemoryTarget;
use crate::{MemoryError, MemoryResult};

const MAX_STUCK_CALLS: usize = 4;
const MAX_INFLIGHT_CALLS: usize = 16;
const PROBE_INTERVAL: Duration = Duration::from_secs(60);

/// External memory provider lifecycle contract (`agent/memory_provider.py::MemoryProvider`).
#[async_trait]
pub trait MemoryProvider: Send + Sync {
    fn name(&self) -> &str;

    fn is_available(&self) -> bool {
        true
    }

    async fn initialize(&self, session_id: &str) -> MemoryResult<()>;

    fn system_prompt_block(&self) -> Option<String> {
        None
    }

    async fn prefetch(&self, query: &str, session_id: &str) -> MemoryResult<Option<String>>;

    async fn sync_turn(
        &self,
        session_id: &str,
        user_text: &str,
        assistant_text: &str,
    ) -> MemoryResult<()>;

    async fn on_memory_write(
        &self,
        _target: MemoryTarget,
        _scope_version: &str,
    ) -> MemoryResult<()> {
        Ok(())
    }

    fn get_tool_schemas(&self) -> Vec<ToolDefinition> {
        Vec::new()
    }

    async fn handle_tool_call(&self, _name: &str, _args: Value) -> MemoryResult<String> {
        Err(MemoryError::Validation {
            failure_class: "unsupported".to_string(),
            message: format!("provider '{}' does not expose custom tools", self.name()),
        })
    }

    async fn shutdown(&self) -> MemoryResult<()> {
        Ok(())
    }
}

/// Circuit breaker preventing hung external memory providers from wedging turns.
#[derive(Debug)]
struct StuckCallGate {
    inflight: AtomicUsize,
    stuck_count: AtomicUsize,
    opened_at: Mutex<Option<Instant>>,
}

impl StuckCallGate {
    fn new() -> Self {
        Self {
            inflight: AtomicUsize::new(0),
            stuck_count: AtomicUsize::new(0),
            opened_at: Mutex::new(None),
        }
    }

    fn try_enter(&self) -> bool {
        if self.inflight.load(Ordering::Relaxed) >= MAX_INFLIGHT_CALLS {
            return false;
        }
        if self.stuck_count.load(Ordering::Relaxed) >= MAX_STUCK_CALLS {
            let mut opened = self.opened_at.lock();
            match *opened {
                Some(t) if t.elapsed() < PROBE_INTERVAL => return false,
                _ => {
                    *opened = Some(Instant::now());
                }
            }
        }
        self.inflight.fetch_add(1, Ordering::Relaxed);
        true
    }

    fn record_success(&self) {
        self.inflight.fetch_sub(1, Ordering::Relaxed);
        self.stuck_count.store(0, Ordering::Relaxed);
        *self.opened_at.lock() = None;
    }

    fn record_failure(&self) {
        self.inflight.fetch_sub(1, Ordering::Relaxed);
        let count = self.stuck_count.fetch_add(1, Ordering::Relaxed) + 1;
        if count >= MAX_STUCK_CALLS {
            *self.opened_at.lock() = Some(Instant::now());
        }
    }
}

/// Coordinates at most one external `MemoryProvider` with secret redaction & circuit breaker.
pub struct MemoryManager {
    provider: Option<Arc<dyn MemoryProvider>>,
    redactor: Arc<Redactor>,
    gate: StuckCallGate,
}

impl MemoryManager {
    pub fn new(provider: Option<Arc<dyn MemoryProvider>>, redactor: Arc<Redactor>) -> Self {
        Self {
            provider,
            redactor,
            gate: StuckCallGate::new(),
        }
    }

    pub fn builtin_only() -> Self {
        Self::new(None, Arc::new(Redactor::new(true)))
    }

    pub fn has_external_provider(&self) -> bool {
        self.provider.is_some()
    }

    /// Prefetch external context for a user prompt (scrubbing secrets before egress).
    pub async fn prefetch(&self, query: &str, session_id: &str) -> Option<String> {
        let provider = self.provider.as_ref()?;
        if is_trivial_prompt(query) || !self.gate.try_enter() {
            return None;
        }
        let safe_query = self.redactor.redact_text(query);
        match provider.prefetch(&safe_query, session_id).await {
            Ok(res) => {
                self.gate.record_success();
                res
            }
            Err(_) => {
                self.gate.record_failure();
                None
            }
        }
    }

    /// Sync a completed turn to the external provider (egress-redacted).
    pub async fn sync_turn(&self, session_id: &str, user_text: &str, assistant_text: &str) {
        let Some(provider) = self.provider.as_ref() else {
            return;
        };
        if !self.gate.try_enter() {
            return;
        }
        let safe_user = self.redactor.redact_text(user_text);
        let safe_asst = self.redactor.redact_text(assistant_text);
        match provider.sync_turn(session_id, &safe_user, &safe_asst).await {
            Ok(()) => self.gate.record_success(),
            Err(_) => self.gate.record_failure(),
        }
    }

    pub async fn on_memory_write(&self, target: MemoryTarget, scope_version: &str) {
        let Some(provider) = self.provider.as_ref() else {
            return;
        };
        if !self.gate.try_enter() {
            return;
        }
        match provider.on_memory_write(target, scope_version).await {
            Ok(()) => self.gate.record_success(),
            Err(_) => self.gate.record_failure(),
        }
    }
}

fn is_trivial_prompt(query: &str) -> bool {
    let trimmed = query.trim().to_ascii_lowercase();
    trimmed.len() < 4
        || matches!(
            trimmed.as_str(),
            "ok" | "okay" | "yes" | "no" | "thanks" | "thank you" | "hi" | "hello" | "continue"
        )
}
