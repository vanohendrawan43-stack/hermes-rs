//! Subagent delegation (`agent/subagents/`) implementing `hermes_types::traits::SubagentRunner`:
//! - Isolated child `AIAgent` instances with fresh conversation & dedicated `task_id`
//! - `DELEGATE_BLOCKED_TOOLS` filtering (`delegate_task` re-enabled only for `role == "orchestrator"`)
//! - Depth cap (`max_spawn_depth = 1`) and rolling concurrency semaphore (`max_concurrent_children = 10`)
//! - Parallel wave execution (`run_wave`) + background worker ledger + per-parent cancellation fan-out

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures::future::join_all;
use hermes_providers::ProviderTransport;
use hermes_types::config::DelegationConfig;
use hermes_types::traits::{
    AuxiliaryLlm, SubagentRunner, SubagentTaskRequest, SubagentTaskResult, ToolContext,
    ToolDispatcher,
};
use hermes_types::{HermesError, Result};
use parking_lot::Mutex;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::agent::{AIAgent, AgentConfig};

/// Tools blocked for delegated child subagents (`agent/subagents/toolsets.py`).
pub const DELEGATE_BLOCKED_TOOLS: &[&str] = &[
    "delegate_task",
    "clarify",
    "memory",
    "send_message",
    "cronjob_manage",
    "desktop_project",
];

/// Filter a toolset/tool list for a child subagent (re-enabling `delegate_task` only
/// when `role == Some("orchestrator")`).
pub fn filter_child_tools(tools: &[String], role: Option<&str>) -> Vec<String> {
    let is_orchestrator = role.is_some_and(|r| r.eq_ignore_ascii_case("orchestrator"));
    tools
        .iter()
        .filter(|name| {
            let n = name.as_str();
            if n == "delegate_task" && is_orchestrator {
                return true;
            }
            !DELEGATE_BLOCKED_TOOLS.contains(&n)
        })
        .cloned()
        .collect()
}

/// Durable entry in the active/background subagent worker ledger.
#[derive(Debug, Clone)]
pub struct WorkerLedgerEntry {
    pub task_id: String,
    pub parent_session_id: String,
    pub goal: String,
    pub completed: bool,
    pub summary: Option<String>,
    pub error: Option<String>,
}

/// Production `SubagentRunner` spawning isolated child `AIAgent` instances.
pub struct LocalSubagentRunner {
    config: DelegationConfig,
    base_agent_config: AgentConfig,
    transport: Arc<dyn ProviderTransport>,
    tool_dispatcher: Option<Arc<dyn ToolDispatcher>>,
    auxiliary: Option<Arc<dyn AuxiliaryLlm>>,
    semaphore: Arc<Semaphore>,
    active_tokens: Mutex<HashMap<String, HashMap<String, CancellationToken>>>,
    ledger: Mutex<HashMap<String, WorkerLedgerEntry>>,
    current_depth: usize,
}

impl LocalSubagentRunner {
    pub fn new(
        config: DelegationConfig,
        base_agent_config: AgentConfig,
        transport: Arc<dyn ProviderTransport>,
        tool_dispatcher: Option<Arc<dyn ToolDispatcher>>,
        auxiliary: Option<Arc<dyn AuxiliaryLlm>>,
    ) -> Self {
        let concurrency = config.max_concurrent_children.max(1);
        Self {
            config,
            base_agent_config,
            transport,
            tool_dispatcher,
            auxiliary,
            semaphore: Arc::new(Semaphore::new(concurrency)),
            active_tokens: Mutex::new(HashMap::new()),
            ledger: Mutex::new(HashMap::new()),
            current_depth: 0,
        }
    }

    pub fn with_depth(mut self, depth: usize) -> Self {
        self.current_depth = depth;
        self
    }

    /// Execute a parallel wave of subagent tasks bounded by `max_concurrent_children`.
    pub async fn run_wave(
        &self,
        requests: Vec<SubagentTaskRequest>,
        parent_ctx: &ToolContext,
    ) -> Vec<Result<SubagentTaskResult>> {
        let futs = requests
            .into_iter()
            .map(|req| self.delegate_task(req, parent_ctx));
        join_all(futs).await
    }

    /// Inspect the subagent worker ledger.
    pub fn ledger_snapshot(&self) -> Vec<WorkerLedgerEntry> {
        self.ledger.lock().values().cloned().collect()
    }
}

#[async_trait]
impl SubagentRunner for LocalSubagentRunner {
    async fn delegate_task(
        &self,
        request: SubagentTaskRequest,
        parent_ctx: &ToolContext,
    ) -> Result<SubagentTaskResult> {
        if self.current_depth >= self.config.max_spawn_depth {
            return Err(HermesError::Validation(format!(
                "subagent spawn depth limit reached ({}/{})",
                self.current_depth, self.config.max_spawn_depth
            )));
        }

        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| HermesError::Cancelled("subagent semaphore closed".to_string()))?;

        let task_id = format!("sub_{}", &Uuid::new_v4().simple().to_string()[..10]);
        let child_token = parent_ctx.cancel_token.child_token();
        self.active_tokens
            .lock()
            .entry(parent_ctx.session_id.clone())
            .or_default()
            .insert(task_id.clone(), child_token.clone());

        self.ledger.lock().insert(
            task_id.clone(),
            WorkerLedgerEntry {
                task_id: task_id.clone(),
                parent_session_id: parent_ctx.session_id.clone(),
                goal: request.goal.clone(),
                completed: false,
                summary: None,
                error: None,
            },
        );

        let mut child_cfg = self.base_agent_config.clone();
        child_cfg.is_subagent = true;
        child_cfg.cwd = parent_ctx.cwd.clone();
        if let Some(ref model) = request.model {
            child_cfg.model = model.clone();
        }
        if let Some(ref toolsets) = request.toolsets {
            child_cfg.enabled_toolsets = filter_child_tools(toolsets, request.role.as_deref());
        } else {
            child_cfg.enabled_toolsets =
                filter_child_tools(&child_cfg.enabled_toolsets, request.role.as_deref());
        }

        let mut child = AIAgent::new(child_cfg, self.transport.clone(), self.auxiliary.clone())
            .with_session_id(format!("{}_{task_id}", parent_ctx.session_id));
        child.task_id = task_id.clone();
        if let Some(ref disp) = self.tool_dispatcher {
            child = child.with_tool_dispatcher(disp.clone());
        }

        let prompt = match request.context {
            Some(ref ctx) if !ctx.trim().is_empty() => {
                format!("Goal:\n{}\n\nContext:\n{}", request.goal, ctx)
            }
            _ => request.goal.clone(),
        };

        // Attach child_token BEFORE run_conversation() so pre-cancelled parent tokens are never overwritten.
        child.interrupts.attach_parent_token(child_token.clone());

        let run_res = if child_token.is_cancelled() {
            Err(crate::CoreError::Interrupted(
                "parent_cancelled".to_string(),
            ))
        } else {
            child.run_conversation(&prompt).await
        };

        // Clean up finished token from active_tokens to prevent memory leaks in 24/7 daemons.
        {
            let mut active = self.active_tokens.lock();
            if let Some(children) = active.get_mut(&parent_ctx.session_id) {
                children.remove(&task_id);
                if children.is_empty() {
                    active.remove(&parent_ctx.session_id);
                }
            }
        }

        let result = match run_res {
            Ok(outcome) => {
                let structured = request
                    .output_schema
                    .as_ref()
                    .and_then(|_| serde_json::from_str(&outcome.final_text).ok());
                if let Some(entry) = self.ledger.lock().get_mut(&task_id) {
                    entry.completed = true;
                    entry.summary = Some(outcome.final_text.clone());
                }
                SubagentTaskResult {
                    task_id,
                    summary: outcome.final_text,
                    completed: true,
                    structured_output: structured,
                    error: None,
                }
            }
            Err(e) => {
                let msg = e.to_string();
                if let Some(entry) = self.ledger.lock().get_mut(&task_id) {
                    entry.completed = false;
                    entry.error = Some(msg.clone());
                }
                SubagentTaskResult {
                    task_id,
                    summary: String::new(),
                    completed: false,
                    structured_output: None,
                    error: Some(msg),
                }
            }
        };

        Ok(result)
    }

    async fn cancel_children(&self, parent_session_id: &str) {
        let tokens: Vec<CancellationToken> = self
            .active_tokens
            .lock()
            .remove(parent_session_id)
            .map(|m| m.into_values().collect())
            .unwrap_or_default();
        for tok in tokens {
            tok.cancel();
        }
    }
}
