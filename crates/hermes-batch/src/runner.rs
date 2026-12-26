//! Parallel Batch Runner (`batch_runner.py` 1:1 port):
//! - Exact CLI flags (`--dataset_file`, `--batch_size`, `--run_name`, `--distribution`, `--resume`,
//!   `--num_workers`, OpenRouter routing, `--reasoning_effort`, `--reasoning_disabled`, `--max_samples`)
//! - Parallel `tokio` worker pool running real `AIAgent::run_conversation`
//! - `batch_{N}.jsonl` written with `sync_all()` (`fsync`)
//! - `checkpoint.json` with `--resume` skip-completed recovery
//! - Zero-reasoning tombstones tracking
//! - ShareGPT `trajectories.jsonl` export with recursive leaf secret redaction
//! - Aggregated `statistics.json`

use std::collections::{BTreeMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Parser;
use hermes_core::agent::{AIAgent, AgentConfig};
use hermes_providers::ProviderTransport;
use hermes_providers::chat_completions::{ChatCompletionsConfig, ChatCompletionsTransport};
use hermes_types::redaction::{RedactMode, Redactor};
use hermes_types::wire::{Message, ReasoningEffort, Role};
use rand::SeedableRng;
use rand::rngs::StdRng;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::distributions::{
    list_distributions, sample_toolsets_from_distribution, validate_distribution,
};

/// Injectable factory constructing a live `AIAgent` for a batch sample.
pub type BatchAgentFactory = Arc<
    dyn Fn(&str, &[String], &BatchRunnerConfig) -> Result<AIAgent, String> + Send + Sync + 'static,
>;

/// CLI flags matching `./reference/hermes-agent/batch_runner.py` 1:1.
#[derive(Debug, Clone, Parser)]
#[command(
    name = "hermes-batch",
    about = "Hermes parallel trajectory batch runner"
)]
pub struct BatchCliArgs {
    #[arg(long = "dataset_file", alias = "dataset-file")]
    pub dataset_file: Option<PathBuf>,

    #[arg(long = "batch_size", alias = "batch-size", default_value_t = 10)]
    pub batch_size: usize,

    #[arg(long = "run_name", alias = "run-name")]
    pub run_name: Option<String>,

    #[arg(long, default_value = "default")]
    pub distribution: String,

    #[arg(long, default_value_t = false)]
    pub resume: bool,

    #[arg(long = "num_workers", alias = "num-workers", default_value_t = 4)]
    pub num_workers: usize,

    #[arg(long = "max_turns", alias = "max-turns", default_value_t = 30)]
    pub max_turns: usize,

    #[arg(long, default_value = "anthropic/claude-opus-4.6")]
    pub model: String,

    #[arg(long = "base_url", alias = "base-url")]
    pub base_url: Option<String>,

    #[arg(long = "api_key", alias = "api-key")]
    pub api_key: Option<String>,

    #[arg(long = "providers_allowed", alias = "providers-allowed")]
    pub providers_allowed: Option<String>,

    #[arg(long = "providers_ignored", alias = "providers-ignored")]
    pub providers_ignored: Option<String>,

    #[arg(long = "providers_order", alias = "providers-order")]
    pub providers_order: Option<String>,

    #[arg(long = "provider_sort", alias = "provider-sort")]
    pub provider_sort: Option<String>,

    #[arg(long = "reasoning_effort", alias = "reasoning-effort")]
    pub reasoning_effort: Option<String>,

    #[arg(
        long = "reasoning_disabled",
        alias = "reasoning-disabled",
        default_value_t = false
    )]
    pub reasoning_disabled: bool,

    #[arg(long = "max_samples", alias = "max-samples")]
    pub max_samples: Option<usize>,

    #[arg(
        long = "list_distributions",
        alias = "list-distributions",
        default_value_t = false
    )]
    pub list_distributions: bool,

    #[arg(long = "output_dir", alias = "output-dir", default_value = "data")]
    pub output_dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct BatchRunnerConfig {
    pub dataset_file: PathBuf,
    pub output_root: PathBuf,
    pub run_name: String,
    pub batch_size: usize,
    pub distribution: String,
    pub num_workers: usize,
    pub max_turns: usize,
    pub model: String,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub reasoning_disabled: bool,
    pub providers_allowed: Vec<String>,
    pub providers_ignored: Vec<String>,
    pub providers_order: Vec<String>,
    pub provider_sort: Option<String>,
    pub max_samples: Option<usize>,
    pub seed: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolCallTally {
    pub count: usize,
    pub success: usize,
    pub failure: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReasoningStats {
    pub total_assistant_turns: usize,
    pub turns_with_reasoning: usize,
    pub turns_without_reasoning: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BatchCheckpoint {
    pub run_name: String,
    pub completed_indices: Vec<usize>,
    pub batches_written: usize,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareGptTurn {
    pub from: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchSampleRecord {
    pub sample_index: usize,
    pub prompt: String,
    pub toolsets: Vec<String>,
    pub conversations: Vec<ShareGptTurn>,
    pub completed: bool,
    pub zero_reasoning_tombstone: bool,
    pub error: Option<String>,
    pub tool_stats: BTreeMap<String, ToolCallTally>,
    pub reasoning_stats: ReasoningStats,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BatchStatistics {
    pub run_name: String,
    pub distribution: String,
    pub total_samples: usize,
    pub completed_samples: usize,
    pub failed_samples: usize,
    pub zero_reasoning_tombstones: usize,
    pub tool_stats: BTreeMap<String, ToolCallTally>,
    pub reasoning_stats: ReasoningStats,
}

/// Recursively redact secrets in every string leaf of a JSON `Value` (`redact_trajectory_value`).
pub fn redact_trajectory_value(val: &Value) -> Value {
    Redactor::new(true).redact_json(val, RedactMode::Standard)
}

fn redact_text(s: &str) -> String {
    Redactor::new(true).redact_text(s)
}

/// Convert a Hermes `Message` history into ShareGPT `from`/`value` turns with secret redaction.
pub fn messages_to_sharegpt(messages: &[Message]) -> Vec<ShareGptTurn> {
    let mut turns = Vec::new();
    for msg in messages {
        let from = match msg.role {
            Role::System | Role::Developer => "system",
            Role::User => "human",
            Role::Assistant => "gpt",
            Role::Tool => "tool",
        };
        let mut text = msg
            .content
            .as_ref()
            .map(|c| c.as_text())
            .unwrap_or_default();
        if matches!(msg.role, Role::Assistant)
            && let Some(ref calls) = msg.tool_calls
            && !calls.is_empty()
        {
            for tc in calls {
                let block = format!(
                    "\n<tool_call>\n{{\"name\": \"{}\", \"arguments\": {}}}\n</tool_call>",
                    tc.function.name, tc.function.arguments
                );
                text.push_str(&block);
            }
        }
        if matches!(msg.role, Role::Tool) {
            text = format!("<tool_response>\n{text}\n</tool_response>");
        }
        turns.push(ShareGptTurn {
            from: from.to_string(),
            value: redact_text(&text),
        });
    }
    turns
}

fn extract_reasoning_stats(messages: &[Message]) -> ReasoningStats {
    let mut stats = ReasoningStats::default();
    for msg in messages {
        if matches!(msg.role, Role::Assistant) {
            stats.total_assistant_turns += 1;
            let content_text = msg
                .content
                .as_ref()
                .map(|c| c.as_text())
                .unwrap_or_default();
            let has_reasoning = msg
                .reasoning
                .as_deref()
                .is_some_and(|r| !r.trim().is_empty())
                || content_text.contains("<REASONING_SCRATCHPAD>")
                || content_text.contains("<think>");
            if has_reasoning {
                stats.turns_with_reasoning += 1;
            } else {
                stats.turns_without_reasoning += 1;
            }
        }
    }
    stats
}

fn extract_tool_stats(messages: &[Message]) -> BTreeMap<String, ToolCallTally> {
    let mut stats: BTreeMap<String, ToolCallTally> = BTreeMap::new();
    let mut id_to_name: BTreeMap<String, String> = BTreeMap::new();
    for msg in messages {
        if matches!(msg.role, Role::Assistant)
            && let Some(ref calls) = msg.tool_calls
        {
            for tc in calls {
                stats.entry(tc.function.name.clone()).or_default().count += 1;
                id_to_name.insert(tc.id.clone(), tc.function.name.clone());
            }
        } else if matches!(msg.role, Role::Tool)
            && let Some(ref cid) = msg.tool_call_id
            && let Some(name) = id_to_name.get(cid)
        {
            let text = msg
                .content
                .as_ref()
                .map(|c| c.as_text())
                .unwrap_or_default();
            let failed = text.trim().is_empty()
                || text.trim().to_ascii_lowercase().starts_with("error:")
                || serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|v| v.as_object().cloned())
                    .is_some_and(|o| {
                        o.get("error").is_some_and(|e| !e.is_null())
                            || o.get("success").and_then(Value::as_bool) == Some(false)
                    });
            let entry = stats.entry(name.clone()).or_default();
            if failed {
                entry.failure += 1;
            } else {
                entry.success += 1;
            }
        }
    }
    stats
}

/// Write lines to `path` and call `file.sync_all()` (`fsync`) to guarantee durability.
fn write_jsonl_fsync(path: &Path, lines: &[String]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .map_err(|e| format!("failed to open '{}': {e}", path.display()))?;
    for line in lines {
        writeln!(file, "{line}").map_err(|e| e.to_string())?;
    }
    file.flush().map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| format!("fsync failed: {e}"))?;
    Ok(())
}

/// Default production `BatchAgentFactory` wired to `ChatCompletionsTransport` + full
/// `ToolRegistry` (`register_all_builtin_tools`) + `AuxiliaryClient` so sampled toolsets
/// from the 17 `toolset_distributions` are genuinely available to `AIAgent`.
pub fn default_batch_agent_factory() -> BatchAgentFactory {
    Arc::new(
        |session_id: &str, toolsets: &[String], cfg: &BatchRunnerConfig| {
            let base_url = cfg
                .base_url
                .clone()
                .or_else(|| std::env::var("OPENAI_BASE_URL").ok())
                .or_else(|| std::env::var("OPENROUTER_BASE_URL").ok())
                .unwrap_or_else(|| "https://openrouter.ai/api/v1".to_string());
            let api_key = cfg
                .api_key
                .clone()
                .or_else(|| std::env::var("OPENAI_API_KEY").ok())
                .or_else(|| std::env::var("OPENROUTER_API_KEY").ok())
                .unwrap_or_default();
            let transport: Arc<dyn ProviderTransport> = Arc::new(
                ChatCompletionsTransport::new(ChatCompletionsConfig::new(
                    base_url,
                    if api_key.is_empty() {
                        None
                    } else {
                        Some(api_key)
                    },
                ))
                .map_err(|e| e.to_string())?,
            );
            let auxiliary: Arc<dyn hermes_types::traits::AuxiliaryLlm> =
                Arc::new(hermes_providers::auxiliary::AuxiliaryClient::new(
                    Arc::clone(&transport),
                    cfg.model.clone(),
                ));

            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let batch_home = cfg.output_root.join(".hermes_batch_state");
            let paths = hermes_types::paths::HermesPaths::from_home(batch_home);
            let db = Arc::new(
                hermes_memory::sqlite::SessionDb::open(
                    paths.state_db_path(),
                    &hermes_types::config::DatabaseConfig::default(),
                )
                .map_err(|e| format!("batch state.db open failed: {e}"))?,
            );
            let mem = Arc::new(parking_lot::Mutex::new(
                hermes_memory::files::MemoryStore::with_defaults(paths.memories_dir()),
            ));
            let backend: Arc<dyn hermes_sandbox::TerminalBackend> =
                Arc::new(hermes_sandbox::local::LocalBackend::new(&cwd));
            let registry = Arc::new(hermes_tools::registry::ToolRegistry::new());
            let _ = hermes_tools::builtin::register_all_builtin_tools(
                &registry,
                hermes_tools::builtin::CoreToolDeps {
                    backend: Arc::clone(&backend),
                    memory: mem,
                    session_db: Arc::clone(&db),
                    skill_roots: Vec::new(),
                    skills_create_dir: paths.skills_dir(),
                    guard_agent_created_skills: false,
                    approval_gate: None,
                    subagent_runner: None,
                    auxiliary_llm: Some(Arc::clone(&auxiliary)),
                    clarify_handler: None,
                    todo_store: Arc::new(hermes_tools::builtin::todo::TodoStore::new()),
                    web_search_base_url: None,
                },
                hermes_tools::builtin::ExtendedToolDeps {
                    backend,
                    auxiliary_llm: Some(Arc::clone(&auxiliary)),
                    cron_store: None,
                    media_output_dir: paths.home().join("cache").join("media"),
                    image_api_base_url: None,
                    image_api_key: None,
                    video_api_base_url: None,
                    video_api_key: None,
                    tts_api_base_url: None,
                    tts_api_key: None,
                    browser_cdp_ws_url: None,
                    browser_vault_path: paths.home().join("browser_vault.json"),
                    browser_vault_passphrase: format!("batch-{}", session_id),
                    cua_driver_url: None,
                    cua_api_token: None,
                    connectors_store: Arc::new(
                        hermes_tools::builtin::connectors::ConnectorsStore::new(),
                    ),
                    discord_api_base_url: None,
                    discord_bot_token: None,
                    kanban_db_path: paths.home().join("kanban.json"),
                    desktop_bridge: None,
                },
            )
            .map_err(|e| format!("batch tool registration failed: {e}"))?;

            let agent_cfg = AgentConfig {
                model: cfg.model.clone(),
                platform: "batch".to_string(),
                cwd,
                enabled_toolsets: toolsets.to_vec(),
                reasoning_effort: if cfg.reasoning_disabled {
                    None
                } else {
                    cfg.reasoning_effort
                },
                max_iterations: Some(cfg.max_turns),
                ..Default::default()
            };
            Ok(AIAgent::new(agent_cfg, transport, Some(auxiliary))
                .with_tool_dispatcher(registry as Arc<dyn hermes_types::traits::ToolDispatcher>)
                .with_session_db(db)
                .with_session_id(session_id))
        },
    )
}

pub struct BatchRunner {
    pub config: BatchRunnerConfig,
    factory: BatchAgentFactory,
}

impl BatchRunner {
    pub fn new(config: BatchRunnerConfig, factory: BatchAgentFactory) -> Result<Self, String> {
        if !validate_distribution(&config.distribution) {
            return Err(format!("Unknown distribution: '{}'", config.distribution));
        }
        if config.batch_size == 0 {
            return Err("batch_size must be >= 1".to_string());
        }
        Ok(Self { config, factory })
    }

    pub fn run_dir(&self) -> PathBuf {
        self.config.output_root.join(&self.config.run_name)
    }

    fn load_dataset(&self) -> Result<Vec<(usize, String)>, String> {
        let raw = std::fs::read_to_string(&self.config.dataset_file).map_err(|e| {
            format!(
                "failed to read dataset '{}': {e}",
                self.config.dataset_file.display()
            )
        })?;
        let mut prompts = Vec::new();
        for (idx, line) in raw.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let val: Value = serde_json::from_str(trimmed)
                .map_err(|e| format!("invalid JSON at dataset line {}: {e}", idx + 1))?;
            let prompt = val
                .get("prompt")
                .or_else(|| val.get("instruction"))
                .or_else(|| val.get("question"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            prompts.push((prompts.len(), prompt));
            if let Some(cap) = self.config.max_samples
                && prompts.len() >= cap
            {
                break;
            }
        }
        Ok(prompts)
    }

    fn load_checkpoint(&self) -> BatchCheckpoint {
        let path = self.run_dir().join("checkpoint.json");
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str::<BatchCheckpoint>(&s).ok())
            .unwrap_or_else(|| BatchCheckpoint {
                run_name: self.config.run_name.clone(),
                completed_indices: Vec::new(),
                batches_written: 0,
                updated_at: chrono::Utc::now().to_rfc3339(),
            })
    }

    fn save_checkpoint(&self, cp: &BatchCheckpoint) -> Result<(), String> {
        let path = self.run_dir().join("checkpoint.json");
        let text = serde_json::to_string_pretty(cp).map_err(|e| e.to_string())?;
        let mut f = File::create(&path).map_err(|e| e.to_string())?;
        f.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())
    }

    /// Execute the full batch run in parallel, writing `batch_{N}.jsonl` (fsync'd),
    /// `checkpoint.json`, ShareGPT `trajectories.jsonl` (redacted), and `statistics.json`.
    pub async fn run(&self, resume: bool) -> Result<BatchStatistics, String> {
        let run_dir = self.run_dir();
        std::fs::create_dir_all(&run_dir).map_err(|e| e.to_string())?;

        let samples = self.load_dataset()?;
        let mut checkpoint = if resume {
            self.load_checkpoint()
        } else {
            BatchCheckpoint {
                run_name: self.config.run_name.clone(),
                completed_indices: Vec::new(),
                batches_written: 0,
                updated_at: chrono::Utc::now().to_rfc3339(),
            }
        };
        let mut done_set: HashSet<usize> = checkpoint.completed_indices.iter().copied().collect();

        // Pre-sample toolsets deterministically per sample index.
        let mut rng = StdRng::seed_from_u64(self.config.seed);
        let mut pending: Vec<(usize, String, Vec<String>)> = Vec::new();
        for (idx, prompt) in &samples {
            let toolsets = sample_toolsets_from_distribution(&self.config.distribution, &mut rng)?;
            if !done_set.contains(idx) {
                pending.push((*idx, prompt.clone(), toolsets));
            }
        }

        let sem = Arc::new(Semaphore::new(self.config.num_workers.max(1)));
        let expect_reasoning =
            !self.config.reasoning_disabled && self.config.reasoning_effort.is_some();

        for chunk in pending.chunks(self.config.batch_size) {
            let mut handles = Vec::with_capacity(chunk.len());
            for (idx, prompt, toolsets) in chunk.iter().cloned() {
                let permit = Arc::clone(&sem)
                    .acquire_owned()
                    .await
                    .map_err(|e| e.to_string())?;
                let factory = Arc::clone(&self.factory);
                let cfg = self.config.clone();
                handles.push(tokio::spawn(async move {
                    let _permit = permit;
                    let sid = format!("batch_{}_{idx}", cfg.run_name);
                    match (factory)(&sid, &toolsets, &cfg) {
                        Ok(mut agent) => match agent.run_conversation(&prompt).await {
                            Ok(_outcome) => {
                                let msgs = agent.messages.clone();
                                let conversations = messages_to_sharegpt(&msgs);
                                let tool_stats = extract_tool_stats(&msgs);
                                let reasoning_stats = extract_reasoning_stats(&msgs);
                                let zero_reasoning_tombstone = expect_reasoning
                                    && reasoning_stats.total_assistant_turns > 0
                                    && reasoning_stats.turns_with_reasoning == 0;
                                BatchSampleRecord {
                                    sample_index: idx,
                                    prompt: redact_text(&prompt),
                                    toolsets,
                                    conversations,
                                    completed: true,
                                    zero_reasoning_tombstone,
                                    error: None,
                                    tool_stats,
                                    reasoning_stats,
                                }
                            }
                            Err(e) => BatchSampleRecord {
                                sample_index: idx,
                                prompt: redact_text(&prompt),
                                toolsets,
                                conversations: Vec::new(),
                                completed: false,
                                zero_reasoning_tombstone: false,
                                error: Some(e.to_string()),
                                tool_stats: BTreeMap::new(),
                                reasoning_stats: ReasoningStats::default(),
                            },
                        },
                        Err(e) => BatchSampleRecord {
                            sample_index: idx,
                            prompt: redact_text(&prompt),
                            toolsets,
                            conversations: Vec::new(),
                            completed: false,
                            zero_reasoning_tombstone: false,
                            error: Some(e),
                            tool_stats: BTreeMap::new(),
                            reasoning_stats: ReasoningStats::default(),
                        },
                    }
                }));
            }

            let mut batch_records = Vec::with_capacity(handles.len());
            for h in handles {
                let rec = h.await.map_err(|e| format!("worker join error: {e}"))?;
                batch_records.push(rec);
            }
            batch_records.sort_by_key(|r| r.sample_index);

            let batch_num = checkpoint.batches_written;
            let batch_path = run_dir.join(format!("batch_{batch_num}.jsonl"));
            let lines: Vec<String> = batch_records
                .iter()
                .map(|r| {
                    let v = serde_json::to_value(r).unwrap_or(Value::Null);
                    redact_trajectory_value(&v).to_string()
                })
                .collect();
            write_jsonl_fsync(&batch_path, &lines)?;

            for r in &batch_records {
                if done_set.insert(r.sample_index) {
                    checkpoint.completed_indices.push(r.sample_index);
                }
            }
            checkpoint.completed_indices.sort_unstable();
            checkpoint.batches_written += 1;
            checkpoint.updated_at = chrono::Utc::now().to_rfc3339();
            self.save_checkpoint(&checkpoint)?;
        }

        // Combine all `batch_{N}.jsonl` into ShareGPT `trajectories.jsonl` + `statistics.json`.
        let mut all_records: Vec<BatchSampleRecord> = Vec::new();
        for b in 0..checkpoint.batches_written {
            let p = run_dir.join(format!("batch_{b}.jsonl"));
            if let Ok(text) = std::fs::read_to_string(&p) {
                for line in text.lines().filter(|l| !l.trim().is_empty()) {
                    if let Ok(rec) = serde_json::from_str::<BatchSampleRecord>(line) {
                        all_records.push(rec);
                    }
                }
            }
        }
        all_records.sort_by_key(|r| r.sample_index);

        let mut stats = BatchStatistics {
            run_name: self.config.run_name.clone(),
            distribution: self.config.distribution.clone(),
            total_samples: all_records.len(),
            ..Default::default()
        };
        let mut traj_lines = Vec::new();
        for rec in &all_records {
            if rec.completed && !rec.zero_reasoning_tombstone {
                stats.completed_samples += 1;
                let entry = redact_trajectory_value(&json!({
                    "sample_index": rec.sample_index,
                    "toolsets": rec.toolsets,
                    "conversations": rec.conversations,
                }));
                traj_lines.push(entry.to_string());
            } else if rec.zero_reasoning_tombstone {
                stats.zero_reasoning_tombstones += 1;
            } else {
                stats.failed_samples += 1;
            }
            for (tool, t) in &rec.tool_stats {
                let agg = stats.tool_stats.entry(tool.clone()).or_default();
                agg.count += t.count;
                agg.success += t.success;
                agg.failure += t.failure;
            }
            stats.reasoning_stats.total_assistant_turns +=
                rec.reasoning_stats.total_assistant_turns;
            stats.reasoning_stats.turns_with_reasoning += rec.reasoning_stats.turns_with_reasoning;
            stats.reasoning_stats.turns_without_reasoning +=
                rec.reasoning_stats.turns_without_reasoning;
        }

        write_jsonl_fsync(&run_dir.join("trajectories.jsonl"), &traj_lines)?;
        let stats_json = serde_json::to_string_pretty(&stats).map_err(|e| e.to_string())?;
        let mut sf = File::create(run_dir.join("statistics.json")).map_err(|e| e.to_string())?;
        sf.write_all(stats_json.as_bytes())
            .map_err(|e| e.to_string())?;
        sf.sync_all().map_err(|e| e.to_string())?;

        Ok(stats)
    }
}

/// Format all 17 distributions for `--list_distributions`.
pub fn format_distributions_listing() -> String {
    let mut out = String::from("Available Toolset Distributions (17):\n");
    for (name, dist) in list_distributions() {
        out.push_str(&format!("- {name}: {}\n", dist.description));
    }
    out
}
