//! Interactive approval queue surfaced via `GET/POST /api/dashboard/approvals`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::telemetry::{DashboardTelemetryHub, TelemetryEventKind};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingApproval {
    pub request_id: String,
    pub session_id: String,
    pub command: String,
    pub reason: String,
    pub created_at: String,
    pub status: String, // "pending" | "allow" | "deny"
    #[serde(default)]
    pub resolved_at: Option<String>,
}

/// Thread-safe approval queue allowing operators to approve/deny commands from the Web Dashboard.
pub struct DashboardApprovalQueue {
    items: Mutex<BTreeMap<String, PendingApproval>>,
    waiters: Mutex<BTreeMap<String, oneshot::Sender<bool>>>,
    telemetry: Arc<DashboardTelemetryHub>,
}

impl DashboardApprovalQueue {
    pub fn new(telemetry: Arc<DashboardTelemetryHub>) -> Self {
        Self {
            items: Mutex::new(BTreeMap::new()),
            waiters: Mutex::new(BTreeMap::new()),
            telemetry,
        }
    }

    pub fn enqueue(
        &self,
        session_id: impl Into<String>,
        command: impl Into<String>,
        reason: impl Into<String>,
    ) -> PendingApproval {
        let req_id = format!("apr_{}", &Uuid::new_v4().simple().to_string()[..10]);
        let item = PendingApproval {
            request_id: req_id.clone(),
            session_id: session_id.into(),
            command: command.into(),
            reason: reason.into(),
            created_at: Utc::now().to_rfc3339(),
            status: "pending".to_string(),
            resolved_at: None,
        };
        self.items.lock().insert(req_id, item.clone());
        self.telemetry.emit(
            item.session_id.clone(),
            TelemetryEventKind::ApprovalRequested,
            format!("Approval requested: {}", item.command),
            None,
            json!({ "request_id": item.request_id, "reason": item.reason }),
        );
        item
    }

    /// Enqueue an approval request and asynchronously wait until an operator clicks
    /// Approve (`Ok(true)`) or Deny (`Ok(false)`) in the Web Dashboard, or `timeout` elapses.
    pub async fn enqueue_and_wait(
        &self,
        session_id: impl Into<String>,
        command: impl Into<String>,
        reason: impl Into<String>,
        timeout: Duration,
    ) -> Result<bool, String> {
        let item = self.enqueue(session_id, command, reason);
        let (tx, rx) = oneshot::channel();
        self.waiters.lock().insert(item.request_id.clone(), tx);
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(allowed)) => Ok(allowed),
            Ok(Err(_)) => Err("approval waiter dropped".to_string()),
            Err(_) => {
                self.waiters.lock().remove(&item.request_id);
                let _ = self.resolve(&item.request_id, "deny");
                Ok(false)
            }
        }
    }

    pub fn list_pending(&self) -> Vec<PendingApproval> {
        self.items
            .lock()
            .values()
            .filter(|a| a.status == "pending")
            .cloned()
            .collect()
    }

    pub fn list_all(&self) -> Vec<PendingApproval> {
        self.items.lock().values().cloned().collect()
    }

    pub fn resolve(&self, request_id: &str, decision: &str) -> Result<PendingApproval, String> {
        let norm = decision.trim().to_ascii_lowercase();
        if !matches!(norm.as_str(), "allow" | "deny") {
            return Err("decision must be 'allow' or 'deny'".to_string());
        }
        let updated = {
            let mut map = self.items.lock();
            let Some(item) = map.get_mut(request_id) else {
                return Err(format!("unknown approval request '{request_id}'"));
            };
            item.status = norm.clone();
            item.resolved_at = Some(Utc::now().to_rfc3339());
            item.clone()
        };
        self.telemetry.emit(
            updated.session_id.clone(),
            TelemetryEventKind::ApprovalResolved,
            format!("Approval {norm}: {}", updated.command),
            None,
            json!({ "request_id": updated.request_id, "decision": norm }),
        );
        if let Some(tx) = self.waiters.lock().remove(request_id) {
            let _ = tx.send(norm == "allow");
        }
        Ok(updated)
    }
}
