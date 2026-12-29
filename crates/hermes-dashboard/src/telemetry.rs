//! Live telemetry hub for real-time SSE trace waterfall streaming (`GET /api/dashboard/events`).

use std::collections::VecDeque;

use chrono::Utc;
use hermes_types::traits::{RuntimeTelemetryEvent, TelemetrySink};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TelemetryEventKind {
    TurnStart,
    TurnEnd,
    LlmLatency,
    ToolCall,
    SubagentWave,
    BudgetWarning,
    RouterDecision,
    ApprovalRequested,
    ApprovalResolved,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetryEvent {
    pub id: String,
    pub timestamp: String,
    pub session_id: String,
    pub kind: TelemetryEventKind,
    pub label: String,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub payload: Value,
}

/// Thread-safe ring-buffered + broadcast telemetry hub for the embedded dashboard.
pub struct DashboardTelemetryHub {
    recent: Mutex<VecDeque<TelemetryEvent>>,
    max_recent: usize,
    tx: broadcast::Sender<TelemetryEvent>,
}

impl Default for DashboardTelemetryHub {
    fn default() -> Self {
        Self::new(256)
    }
}

impl DashboardTelemetryHub {
    pub fn new(max_recent: usize) -> Self {
        let (tx, _) = broadcast::channel(512);
        Self {
            recent: Mutex::new(VecDeque::with_capacity(max_recent)),
            max_recent: max_recent.max(16),
            tx,
        }
    }

    /// Record and broadcast a telemetry event to all connected SSE clients.
    pub fn emit(
        &self,
        session_id: impl Into<String>,
        kind: TelemetryEventKind,
        label: impl Into<String>,
        duration_ms: Option<u64>,
        payload: Value,
    ) -> TelemetryEvent {
        let ev = TelemetryEvent {
            id: format!("ev_{}", &Uuid::new_v4().simple().to_string()[..12]),
            timestamp: Utc::now().to_rfc3339(),
            session_id: session_id.into(),
            kind,
            label: label.into(),
            duration_ms,
            payload,
        };
        {
            let mut ring = self.recent.lock();
            if ring.len() >= self.max_recent {
                ring.pop_front();
            }
            ring.push_back(ev.clone());
        }
        let _ = self.tx.send(ev.clone());
        ev
    }

    pub fn recent_events(&self) -> Vec<TelemetryEvent> {
        self.recent.lock().iter().cloned().collect()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<TelemetryEvent> {
        self.tx.subscribe()
    }
}

impl TelemetrySink for DashboardTelemetryHub {
    fn emit(&self, event: RuntimeTelemetryEvent) {
        let kind = match event.kind.as_str() {
            "turn_start" => TelemetryEventKind::TurnStart,
            "turn_end" => TelemetryEventKind::TurnEnd,
            "llm_latency" => TelemetryEventKind::LlmLatency,
            "tool_call" => TelemetryEventKind::ToolCall,
            "subagent_wave" => TelemetryEventKind::SubagentWave,
            "budget_warning" => TelemetryEventKind::BudgetWarning,
            "router.decision" | "router_decision" => TelemetryEventKind::RouterDecision,
            "approval_requested" => TelemetryEventKind::ApprovalRequested,
            "approval_resolved" => TelemetryEventKind::ApprovalResolved,
            _ => TelemetryEventKind::TurnStart,
        };
        let payload = json!({
            "raw_kind": event.kind,
            "detail": event.detail,
            "cost_usd": event.cost_usd,
        });
        DashboardTelemetryHub::emit(
            self,
            event.session_id.unwrap_or_else(|| "system".to_string()),
            kind,
            event.detail,
            event.latency_ms,
            payload,
        );
    }
}
