//! `AIAgent` facade composing transport, tool dispatcher, `SessionDb`,
//! `MemoryStore`, `ContextEngine`, `SystemPromptBuilder`, `InterruptController`,
//! `CheckpointManager`, `HookRunner`, and `ReviewSignals`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use hermes_memory::curator::ReviewSignals;
use hermes_memory::files::MemoryStore;
use hermes_memory::semantic::SemanticMemoryIndex;
use hermes_memory::skills::SkillEntry;
use hermes_memory::sqlite::SessionDb;
use hermes_providers::ProviderTransport;
use hermes_types::config::CompressionConfig;
use hermes_types::session_rules::{DEFAULT_HEX_LEN, new_session_id};
use hermes_types::traits::{AuxiliaryLlm, BudgetChecker, TelemetrySink, ToolDispatcher};
use hermes_types::wire::{FinishReason, Message, ReasoningEffort, TokenUsage};
use serde::{Deserialize, Serialize};

use crate::CoreResult;
use crate::checkpoints::CheckpointManager;
use crate::compaction::{ContextCompressor, ContextEngine};
use crate::hooks::HookRunner;
use crate::interrupt::InterruptController;
use crate::loop_runner::{run_conversation, run_conversation_content};
use crate::prompt::{SystemPromptBuilder, SystemPromptInputs};

/// Runtime configuration for an `AIAgent` instance.
#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub model: String,
    pub platform: String,
    pub cwd: PathBuf,
    pub enabled_toolsets: Vec<String>,
    pub context_length: usize,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub streaming: bool,
    pub max_iterations: Option<usize>,
    pub run_budget_seconds: Option<u64>,
    pub is_subagent: bool,
    pub compression: CompressionConfig,
    pub memory_nudge_interval: usize,
    pub skill_nudge_interval: usize,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            model: "anthropic/claude-opus-4.6".to_string(),
            platform: "cli".to_string(),
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            enabled_toolsets: vec!["hermes-cli".to_string()],
            context_length: 200_000,
            max_tokens: Some(8192),
            temperature: None,
            reasoning_effort: None,
            streaming: true,
            max_iterations: None,
            run_budget_seconds: None,
            is_subagent: false,
            compression: CompressionConfig::default(),
            memory_nudge_interval: 10,
            skill_nudge_interval: 10,
        }
    }
}

/// Summary returned by `AIAgent::run_conversation`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnOutcome {
    pub final_text: String,
    pub finish_reason: FinishReason,
    pub api_calls: usize,
    pub tool_iterations: usize,
    pub usage: TokenUsage,
    pub should_review_memory: bool,
    pub should_review_skill: bool,
}

/// Real-time turn event emitted by `AIAgent::run_conversation` to interactive callers
/// (async `ratatui` TUI and `TuiGatewayServer`, Wave 2B).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TurnEvent {
    TextDelta(String),
    ThinkingDelta(String),
    ToolStarted {
        call_id: String,
        name: String,
        args_preview: String,
    },
    ToolFinished {
        call_id: String,
        name: String,
        ok: bool,
        latency_ms: u64,
    },
    SubagentUpdate {
        id: String,
        role: String,
        status: String,
    },
    TurnFinished {
        final_text: String,
        tokens: u64,
        cost_usd: f64,
    },
    TurnError(String),
}

/// Core Hermes agent runtime (`run_agent.py::AIAgent`).
pub struct AIAgent {
    pub session_id: String,
    pub task_id: String,
    pub config: AgentConfig,
    pub transport: Arc<dyn ProviderTransport>,
    pub fallback_transport: Option<Arc<dyn ProviderTransport>>,
    pub tool_dispatcher: Option<Arc<dyn ToolDispatcher>>,
    pub db: Option<Arc<SessionDb>>,
    pub budget_guard: Option<Arc<dyn BudgetChecker>>,
    pub telemetry: Option<Arc<dyn TelemetrySink>>,
    pub semantic_index: Option<Arc<SemanticMemoryIndex>>,
    pub turn_events: Option<tokio::sync::mpsc::UnboundedSender<TurnEvent>>,
    pub record_replay_traces: bool,
    pub memory_store: Option<MemoryStore>,
    pub skills: Option<BTreeMap<String, SkillEntry>>,
    pub compressor: Box<dyn ContextEngine>,
    pub prompt_inputs: SystemPromptInputs,
    pub prompt_builder: SystemPromptBuilder,
    pub interrupts: Arc<InterruptController>,
    pub checkpoints: CheckpointManager,
    pub hooks: HookRunner,
    pub review_signals: ReviewSignals,
    pub messages: Vec<Message>,
}

impl AIAgent {
    pub fn new(
        config: AgentConfig,
        transport: Arc<dyn ProviderTransport>,
        auxiliary: Option<Arc<dyn AuxiliaryLlm>>,
    ) -> Self {
        let session_id = new_session_id(None, DEFAULT_HEX_LEN);
        let task_id = format!("task_{session_id}");
        let compressor = Box::new(ContextCompressor::new(
            config.compression.clone(),
            auxiliary,
        ));
        let review_signals =
            ReviewSignals::new(config.memory_nudge_interval, config.skill_nudge_interval);
        let interrupts = Arc::new(InterruptController::new(session_id.clone()));

        Self {
            session_id,
            task_id,
            config,
            transport,
            fallback_transport: None,
            tool_dispatcher: None,
            db: None,
            budget_guard: None,
            telemetry: None,
            semantic_index: None,
            turn_events: None,
            record_replay_traces: false,
            memory_store: None,
            skills: None,
            compressor,
            prompt_inputs: SystemPromptInputs::default(),
            prompt_builder: SystemPromptBuilder::new(),
            interrupts,
            checkpoints: CheckpointManager::new(),
            hooks: HookRunner::new(),
            review_signals,
            messages: Vec::new(),
        }
    }

    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = session_id.into();
        self
    }

    pub fn with_tool_dispatcher(mut self, dispatcher: Arc<dyn ToolDispatcher>) -> Self {
        self.tool_dispatcher = Some(dispatcher);
        self
    }

    pub fn with_fallback_transport(mut self, fallback: Arc<dyn ProviderTransport>) -> Self {
        self.fallback_transport = Some(fallback);
        self
    }

    pub fn with_session_db(mut self, db: Arc<SessionDb>) -> Self {
        self.db = Some(db);
        self
    }

    pub fn with_budget_guard(mut self, guard: Arc<dyn BudgetChecker>) -> Self {
        self.budget_guard = Some(guard);
        self
    }

    pub fn with_telemetry(mut self, sink: Arc<dyn TelemetrySink>) -> Self {
        self.telemetry = Some(sink);
        self
    }

    pub fn with_semantic_index(mut self, index: Arc<SemanticMemoryIndex>) -> Self {
        self.semantic_index = Some(index);
        self
    }

    pub fn with_turn_events(mut self, tx: tokio::sync::mpsc::UnboundedSender<TurnEvent>) -> Self {
        self.turn_events = Some(tx);
        self
    }

    pub fn set_turn_events(&mut self, tx: Option<tokio::sync::mpsc::UnboundedSender<TurnEvent>>) {
        self.turn_events = tx;
    }

    pub fn emit_turn_event(&self, event: TurnEvent) {
        if let Some(ref tx) = self.turn_events {
            let _ = tx.send(event);
        }
    }

    /// Explicitly invoke `ContextCompressor` on the current message history under the commit fence
    /// (used by `/compress` / `/compact` in REPL and TUI). Returns `(before_msgs, after_msgs)`.
    pub async fn compact_now(&mut self) -> CoreResult<(usize, usize)> {
        let before = self.messages.len();
        let fence = self.interrupts.fence();
        let _write_guard = fence.write().await;
        let max_tokens = self.config.max_tokens.unwrap_or(8192) as usize;
        let outcome = self
            .compressor
            .compress(&self.messages, self.config.context_length, max_tokens)
            .await?;
        if outcome.compressed {
            self.messages = outcome.messages;
            self.prompt_builder.invalidate();
        }
        Ok((before, self.messages.len()))
    }

    pub fn with_replay_recording(mut self, enabled: bool) -> Self {
        self.record_replay_traces = enabled;
        self
    }

    pub fn with_memory_store(mut self, store: MemoryStore) -> Self {
        self.memory_store = Some(store);
        self
    }

    pub fn with_skills(mut self, skills: BTreeMap<String, SkillEntry>) -> Self {
        self.skills = Some(skills);
        self
    }

    /// Build or return the cached 3-tier system prompt.
    pub fn ensure_system_prompt(&mut self) -> String {
        self.prompt_builder.get_or_build(
            &self.prompt_inputs,
            self.memory_store.as_ref(),
            self.skills.as_ref(),
        )
    }

    /// Append a message to in-memory transcript and persist to `SessionDb` if attached.
    pub fn push_and_persist(&mut self, msg: Message) -> CoreResult<()> {
        if let Some(ref db) = self.db {
            db.append_message(&self.session_id, &msg)?;
        }
        self.messages.push(msg);
        Ok(())
    }

    /// Rewind the in-memory transcript back to the Nth recorded checkpoint.
    pub fn rewind_to_checkpoint(&mut self, checkpoint_index: usize) -> CoreResult<usize> {
        let target_len = self.checkpoints.rewind_len(checkpoint_index)?;
        self.messages.truncate(target_len);
        Ok(target_len)
    }

    /// Run one full conversation turn (`run_agent.py::AIAgent.run_conversation`).
    pub async fn run_conversation(&mut self, user_input: &str) -> CoreResult<TurnOutcome> {
        run_conversation(self, user_input).await
    }

    /// Run one full conversation turn with multimodal `MessageContent` (text + images).
    pub async fn run_conversation_content(
        &mut self,
        user_content: hermes_types::wire::MessageContent,
    ) -> CoreResult<TurnOutcome> {
        run_conversation_content(self, user_content).await
    }
}
