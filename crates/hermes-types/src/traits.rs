//! Core dependency-inversion abstraction traits shared across crates so
//! `hermes-core`, `hermes-tools`, `hermes-memory`, `hermes-providers`, and
//! `hermes-gateway` compose cleanly with zero circular crate dependencies.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::Result;
use crate::wire::{Message, ToolCall, ToolDefinition, ToolResult};

// =============================================================================
// Tool & ToolDispatcher
// =============================================================================

/// Runtime context supplied to every tool invocation.
#[derive(Debug, Clone)]
pub struct ToolContext {
    pub session_id: String,
    pub task_id: String,
    pub platform: String,
    pub cwd: PathBuf,
    pub cancel_token: CancellationToken,
    pub is_subagent: bool,
    pub is_background_review: bool,
}

/// A single executable tool (built-in, MCP, or plugin-provided).
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn toolset(&self) -> &str;
    fn definition(&self) -> ToolDefinition;

    /// Whether this tool may execute concurrently with other parallel-safe tools.
    fn is_parallel_safe(&self) -> bool {
        false
    }

    /// Optional per-tool execution timeout override (defaults to batch timeout, 420s).
    fn execution_timeout(&self) -> Option<Duration> {
        None
    }

    /// Availability probe (`check_fn` equivalent).
    async fn is_available(&self) -> bool {
        true
    }

    /// Execute the tool with parsed JSON arguments.
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolResult>;
}

/// Dispatches tool calls and exposes active tool definitions to `hermes-core`.
#[async_trait]
pub trait ToolDispatcher: Send + Sync {
    /// Return sanitized, active `ToolDefinition`s for the requested toolsets.
    async fn get_definitions(&self, enabled_toolsets: &[String]) -> Result<Vec<ToolDefinition>>;

    /// Execute a single tool call.
    async fn dispatch(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult>;

    /// Execute a batch of tool calls (honoring parallel/sequential segment admission
    /// and returning results in the exact order of `calls`).
    async fn execute_batch(
        &self,
        calls: &[ToolCall],
        ctx: &ToolContext,
    ) -> Result<Vec<(String, ToolResult)>>;
}

// =============================================================================
// ApprovalGate
// =============================================================================

/// Decision emitted by `ApprovalGate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum ApprovalDecision {
    Allow,
    AllowSession,
    AllowAlways,
    Deny { reason: String },
}

impl ApprovalDecision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allow | Self::AllowSession | Self::AllowAlways)
    }
}

/// Policy and interactive approval gate for commands, tool calls, and memory/skill writes.
#[async_trait]
pub trait ApprovalGate: Send + Sync {
    async fn check_command(&self, command: &str, ctx: &ToolContext) -> Result<ApprovalDecision>;

    async fn check_tool(
        &self,
        tool_name: &str,
        args: &Value,
        ctx: &ToolContext,
    ) -> Result<ApprovalDecision>;

    async fn check_write(
        &self,
        target: &str,
        content: &str,
        ctx: &ToolContext,
    ) -> Result<ApprovalDecision>;
}

// =============================================================================
// SubagentRunner
// =============================================================================

/// Request to spawn an isolated child subagent (`delegate_task`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentTaskRequest {
    pub goal: String,
    #[serde(default)]
    pub context: Option<String>,
    #[serde(default)]
    pub toolsets: Option<Vec<String>>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub background: bool,
    #[serde(default)]
    pub use_worktree: bool,
    #[serde(default)]
    pub output_schema: Option<Value>,
}

/// Outcome of a delegated subagent task.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentTaskResult {
    pub task_id: String,
    pub summary: String,
    pub completed: bool,
    #[serde(default)]
    pub structured_output: Option<Value>,
    #[serde(default)]
    pub error: Option<String>,
}

/// Subagent delegation interface invoked by `hermes-core` / `delegate_task`.
#[async_trait]
pub trait SubagentRunner: Send + Sync {
    async fn delegate_task(
        &self,
        request: SubagentTaskRequest,
        parent_ctx: &ToolContext,
    ) -> Result<SubagentTaskResult>;

    async fn cancel_children(&self, parent_session_id: &str);
}

// =============================================================================
// CronStore
// =============================================================================

/// Authored cron job definition (`cron/job_definition.py`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CronJobRecord {
    pub id: String,
    pub name: Option<String>,
    pub schedule: String,
    pub prompt: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub deliver: Option<Value>,
    #[serde(default)]
    pub next_run_at: Option<String>,
    #[serde(default)]
    pub extra: BTreeMap<String, Value>,
}

fn default_enabled() -> bool {
    true
}

/// Cron persistence contract shared between `cronjob_manage` tool and `hermes-gateway::cron`.
#[async_trait]
pub trait CronStore: Send + Sync {
    async fn list_jobs(&self) -> Result<Vec<CronJobRecord>>;
    async fn get_job(&self, id: &str) -> Result<Option<CronJobRecord>>;
    async fn upsert_job(&self, job: CronJobRecord) -> Result<CronJobRecord>;
    async fn delete_job(&self, id: &str) -> Result<bool>;
}

// =============================================================================
// AuxiliaryLlm
// =============================================================================

/// Request parameters for auxiliary LLM calls (compression, summaries, smart approval, review).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuxiliaryLlmRequest {
    pub task: String,
    pub messages: Vec<Message>,
    #[serde(default)]
    pub model_override: Option<String>,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
}

/// Auxiliary LLM client trait (`agent/auxiliary_client.py::call_llm`).
#[async_trait]
pub trait AuxiliaryLlm: Send + Sync {
    async fn call_llm(&self, request: AuxiliaryLlmRequest) -> Result<Message>;
}

// =============================================================================
// BudgetChecker (Fase 10 Extension — Dependency Inversion)
// =============================================================================

/// Preflight budget verdict emitted by `BudgetChecker::check_budget`.
#[derive(Debug, Clone, PartialEq)]
pub enum BudgetVerdict {
    Allow {
        warning: Option<String>,
        utilization_ratio: f64,
    },
    DowngradeToModel {
        fallback_model: String,
        reason: String,
    },
    HardStop {
        reason: String,
    },
}

/// Snapshot of accumulated spend across daily, monthly, and session windows.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BudgetSnapshot {
    pub daily_spend_usd: f64,
    pub monthly_spend_usd: f64,
    pub session_spend_usd: f64,
    pub daily_limit_usd: Option<f64>,
    pub monthly_limit_usd: Option<f64>,
    pub per_session_limit_usd: Option<f64>,
    pub total_calls: usize,
}

/// Shared budget guardrail contract implemented by `hermes-memory::budget::BudgetGuard`
/// and consumed by `hermes-providers::router::ModelRouter` and `hermes-core::loop_runner`.
pub trait BudgetChecker: Send + Sync {
    /// Evaluate whether a new API call for `(session_id, profile, model)` is permitted.
    fn check_budget(&self, session_id: &str, profile: &str, model: &str) -> BudgetVerdict;

    /// Record completed API call usage & return the computed USD cost.
    fn record_usage(
        &self,
        session_id: &str,
        profile: &str,
        model: &str,
        usage: &crate::wire::TokenUsage,
    ) -> Result<f64>;

    /// Return current spend snapshot for status displays (`hermes usage` / `/usage`).
    fn snapshot(&self, session_id: Option<&str>, profile: &str) -> BudgetSnapshot;
}

// =============================================================================
// TelemetrySink (Wave 2A — Acyclic Live Telemetry Event Bus)
// =============================================================================

/// Normalized live runtime telemetry event emitted by `AIAgent`, `ToolRegistry`,
/// `GatewayRunner`, and `CronRunner`, and consumed by `DashboardTelemetryHub`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeTelemetryEvent {
    pub kind: String,
    pub session_id: Option<String>,
    pub detail: String,
    pub latency_ms: Option<u64>,
    pub cost_usd: Option<f64>,
}

/// Acyclic sink trait implemented by `hermes-dashboard::telemetry::DashboardTelemetryHub`.
pub trait TelemetrySink: Send + Sync {
    fn emit(&self, event: RuntimeTelemetryEvent);
}
