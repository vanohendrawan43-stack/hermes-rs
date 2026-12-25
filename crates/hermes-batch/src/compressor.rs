//! ShareGPT Trajectory Compressor (`trajectory_compressor.py` 1:1 port):
//! - Exact CLI flags (`--input`, `--output`, `--config`, `--target_max_tokens`,
//!   `--summary_target_tokens`, `--protect_last_n_turns`, `--max_concurrent_requests`,
//!   `--sample_percent`, `--summarization_model`, `--skip_under_target`, `--save_over_limit`)
//! - Async `tokio::sync::Semaphore`-bounded parallel compression via `AuxiliaryLlm` (with deterministic fallback)
//! - Hard ShareGPT boundary snapping invariant: NEVER splits a `gpt` `<tool_call>` / `tool` `<tool_response>` pair
//! - Emits `compression_metrics.json`

use std::collections::HashSet;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Parser;
use hermes_types::traits::{AuxiliaryLlm, AuxiliaryLlmRequest};
use hermes_types::wire::Message;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::runner::ShareGptTurn;

/// CLI flags matching `./reference/hermes-agent/trajectory_compressor.py` 1:1.
#[derive(Debug, Clone, Parser)]
#[command(
    name = "hermes-compress",
    about = "Hermes ShareGPT trajectory compressor"
)]
pub struct CompressCliArgs {
    #[arg(long)]
    pub input: PathBuf,

    #[arg(long)]
    pub output: Option<PathBuf>,

    #[arg(long)]
    pub config: Option<PathBuf>,

    #[arg(
        long = "target_max_tokens",
        alias = "target-max-tokens",
        default_value_t = 15250
    )]
    pub target_max_tokens: usize,

    #[arg(
        long = "summary_target_tokens",
        alias = "summary-target-tokens",
        default_value_t = 750
    )]
    pub summary_target_tokens: usize,

    #[arg(
        long = "protect_last_n_turns",
        alias = "protect-last-n-turns",
        default_value_t = 4
    )]
    pub protect_last_n_turns: usize,

    #[arg(
        long = "max_concurrent_requests",
        alias = "max-concurrent-requests",
        default_value_t = 16
    )]
    pub max_concurrent_requests: usize,

    #[arg(long = "sample_percent", alias = "sample-percent")]
    pub sample_percent: Option<f64>,

    #[arg(
        long = "summarization_model",
        alias = "summarization-model",
        default_value = "google/gemini-3-flash-preview"
    )]
    pub summarization_model: String,

    #[arg(
        long = "skip_under_target",
        alias = "skip-under-target",
        default_value_t = true
    )]
    pub skip_under_target: bool,

    #[arg(
        long = "save_over_limit",
        alias = "save-over-limit",
        default_value_t = true
    )]
    pub save_over_limit: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompressionConfig {
    pub target_max_tokens: usize,
    pub summary_target_tokens: usize,
    pub protect_first_system: bool,
    pub protect_first_human: bool,
    pub protect_first_gpt: bool,
    pub protect_first_tool: bool,
    pub protect_last_n_turns: usize,
    pub summarization_model: String,
    pub max_concurrent_requests: usize,
    pub skip_under_target: bool,
    pub save_over_limit: bool,
    pub metrics_output_file: String,
}

impl Default for CompressionConfig {
    fn default() -> Self {
        Self {
            target_max_tokens: 15_250,
            summary_target_tokens: 750,
            protect_first_system: true,
            protect_first_human: true,
            protect_first_gpt: true,
            protect_first_tool: true,
            protect_last_n_turns: 4,
            summarization_model: "google/gemini-3-flash-preview".to_string(),
            max_concurrent_requests: 16,
            skip_under_target: true,
            save_over_limit: true,
            metrics_output_file: "compression_metrics.json".to_string(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TrajectoryMetrics {
    pub original_tokens: usize,
    pub compressed_tokens: usize,
    pub tokens_saved: usize,
    pub compression_ratio: f64,
    pub original_turns: usize,
    pub compressed_turns: usize,
    pub was_compressed: bool,
    pub still_over_limit: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AggregateCompressionMetrics {
    pub total_trajectories: usize,
    pub compressed_count: usize,
    pub skipped_under_target: usize,
    pub still_over_limit: usize,
    pub total_original_tokens: usize,
    pub total_compressed_tokens: usize,
    pub total_tokens_saved: usize,
    pub per_trajectory: Vec<TrajectoryMetrics>,
}

/// Heuristic token estimator (~4 chars per token, matching `trajectory_compressor.py` fallback).
pub fn estimate_tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

pub fn count_trajectory_tokens(turns: &[ShareGptTurn]) -> usize {
    turns.iter().map(|t| estimate_tokens(&t.value)).sum()
}

/// Identify protected head/tail turn indices (`trajectory_compressor.py::_find_protected_indices`).
pub fn find_protected_indices(
    turns: &[ShareGptTurn],
    cfg: &CompressionConfig,
) -> (HashSet<usize>, usize, usize) {
    let n = turns.len();
    let mut first_seen: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for (i, t) in turns.iter().enumerate() {
        first_seen.entry(t.from.as_str()).or_insert(i);
    }
    let mut protected = HashSet::new();
    for (role, enabled) in [
        ("system", cfg.protect_first_system),
        ("human", cfg.protect_first_human),
        ("gpt", cfg.protect_first_gpt),
        ("tool", cfg.protect_first_tool),
    ] {
        if enabled && let Some(&idx) = first_seen.get(role) {
            protected.insert(idx);
        }
    }
    let tail_start = n.saturating_sub(cfg.protect_last_n_turns);
    for i in tail_start..n {
        protected.insert(i);
    }
    let head_max = protected.iter().copied().filter(|&i| i < n / 2).max();
    let tail_min = protected.iter().copied().filter(|&i| i >= n / 2).min();
    let comp_start = head_max.map(|i| i + 1).unwrap_or(0);
    let comp_end = tail_min.unwrap_or(n);
    (protected, comp_start, comp_end)
}

/// ShareGPT boundary snapping invariant (`trajectory_compressor.py::_snap_boundary`):
/// Moves `idx` onto the nearest boundary within `[min_idx, max_idx]` that NEVER lands on a
/// `"tool"` turn (so a `gpt` `<tool_call>` / `tool` `<tool_response>` pair is never split).
/// Forward is preferred; backward only if no clean boundary lies ahead.
pub fn snap_boundary(turns: &[ShareGptTurn], idx: usize, min_idx: usize, max_idx: usize) -> usize {
    let is_clean = |i: usize| i >= turns.len() || turns[i].from != "tool";
    let mut forward = idx.clamp(min_idx, max_idx);
    while forward < max_idx && !is_clean(forward) {
        forward += 1;
    }
    if is_clean(forward) {
        return forward;
    }
    let mut backward = idx.clamp(min_idx, max_idx);
    while backward > min_idx && !is_clean(backward) {
        backward -= 1;
    }
    backward
}

/// Compress a single ShareGPT trajectory to fit within `cfg.target_max_tokens`.
pub async fn compress_trajectory(
    turns: &[ShareGptTurn],
    cfg: &CompressionConfig,
    aux_llm: Option<&Arc<dyn AuxiliaryLlm>>,
) -> (Vec<ShareGptTurn>, TrajectoryMetrics) {
    let orig_tokens = count_trajectory_tokens(turns);
    let mut metrics = TrajectoryMetrics {
        original_tokens: orig_tokens,
        compressed_tokens: orig_tokens,
        tokens_saved: 0,
        compression_ratio: 1.0,
        original_turns: turns.len(),
        compressed_turns: turns.len(),
        was_compressed: false,
        still_over_limit: orig_tokens > cfg.target_max_tokens,
    };

    if cfg.skip_under_target && orig_tokens <= cfg.target_max_tokens {
        return (turns.to_vec(), metrics);
    }

    let (_protected, raw_start, raw_end) = find_protected_indices(turns, cfg);
    let n = turns.len();
    let start = snap_boundary(turns, raw_start, 0, n);
    let end = snap_boundary(turns, raw_end, start, n);
    if start >= end {
        return (turns.to_vec(), metrics);
    }

    // Build summary text via AuxiliaryLlm (or deterministic factual fallback).
    let mut middle_excerpt = String::new();
    for (offset, t) in turns[start..end].iter().enumerate() {
        let preview: String = t.value.chars().take(240).collect();
        middle_excerpt.push_str(&format!(
            "[Turn {} - {}]: {}\n",
            start + offset,
            t.from.to_uppercase(),
            preview
        ));
    }

    let summary_text = if let Some(llm) = aux_llm {
        let prompt = format!(
            "Summarize these {} conversation turns concisely starting with '[CONTEXT SUMMARY]:':\n\n{}",
            end - start,
            middle_excerpt
        );
        match llm
            .call_llm(AuxiliaryLlmRequest {
                task: "trajectory_compression".to_string(),
                messages: vec![Message::user(prompt)],
                model_override: Some(cfg.summarization_model.clone()),
                temperature: Some(0.3),
                max_tokens: Some((cfg.summary_target_tokens * 2) as u32),
            })
            .await
        {
            Ok(msg) => {
                let raw = msg
                    .content
                    .as_ref()
                    .map(|c| c.as_text())
                    .unwrap_or_default();
                let trimmed = raw.trim();
                if trimmed.starts_with("[CONTEXT SUMMARY]:") {
                    trimmed.to_string()
                } else {
                    format!("[CONTEXT SUMMARY]: {trimmed}")
                }
            }
            Err(_) => format!(
                "[CONTEXT SUMMARY]: Summarized {} intermediate turns (indices {}..{}).",
                end - start,
                start,
                end
            ),
        }
    } else {
        format!(
            "[CONTEXT SUMMARY]: Summarized {} intermediate turns (indices {}..{}).",
            end - start,
            start,
            end
        )
    };

    let mut out = Vec::with_capacity(start + 1 + (n - end));
    out.extend_from_slice(&turns[..start]);
    out.push(ShareGptTurn {
        from: "human".to_string(),
        value: summary_text,
    });
    out.extend_from_slice(&turns[end..]);

    let comp_tokens = count_trajectory_tokens(&out);
    metrics.compressed_tokens = comp_tokens;
    metrics.tokens_saved = orig_tokens.saturating_sub(comp_tokens);
    metrics.compression_ratio = if orig_tokens > 0 {
        comp_tokens as f64 / orig_tokens as f64
    } else {
        1.0
    };
    metrics.compressed_turns = out.len();
    metrics.was_compressed = true;
    metrics.still_over_limit = comp_tokens > cfg.target_max_tokens;
    (out, metrics)
}

/// Compress an entire ShareGPT JSONL file in parallel with semaphore concurrency control,
/// writing the compressed JSONL and `compression_metrics.json`.
pub async fn compress_jsonl_file(
    input_path: &Path,
    output_path: &Path,
    cfg: &CompressionConfig,
    aux_llm: Option<Arc<dyn AuxiliaryLlm>>,
) -> Result<AggregateCompressionMetrics, String> {
    let raw = std::fs::read_to_string(input_path)
        .map_err(|e| format!("failed to read '{}': {e}", input_path.display()))?;
    let mut entries: Vec<Value> = Vec::new();
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            entries.push(v);
        }
    }

    let sem = Arc::new(Semaphore::new(cfg.max_concurrent_requests.max(1)));
    let mut handles = Vec::with_capacity(entries.len());
    for (idx, entry) in entries.into_iter().enumerate() {
        let permit = Arc::clone(&sem)
            .acquire_owned()
            .await
            .map_err(|e| e.to_string())?;
        let c = cfg.clone();
        let llm = aux_llm.clone();
        handles.push(tokio::spawn(async move {
            let _permit = permit;
            let turns: Vec<ShareGptTurn> = entry
                .get("conversations")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let (compressed_turns, m) = compress_trajectory(&turns, &c, llm.as_ref()).await;
            let mut updated = entry;
            if let Some(obj) = updated.as_object_mut() {
                obj.insert(
                    "conversations".to_string(),
                    serde_json::to_value(&compressed_turns).unwrap_or_else(|_| json!([])),
                );
            }
            (idx, updated, m)
        }));
    }

    let mut results = Vec::with_capacity(handles.len());
    for h in handles {
        results.push(h.await.map_err(|e| e.to_string())?);
    }
    results.sort_by_key(|(idx, _, _)| *idx);

    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut out_file = File::create(output_path).map_err(|e| e.to_string())?;
    let mut agg = AggregateCompressionMetrics {
        total_trajectories: results.len(),
        ..Default::default()
    };

    for (_, updated, m) in results {
        agg.total_original_tokens += m.original_tokens;
        agg.total_compressed_tokens += m.compressed_tokens;
        agg.total_tokens_saved += m.tokens_saved;
        if m.was_compressed {
            agg.compressed_count += 1;
        } else {
            agg.skipped_under_target += 1;
        }
        if m.still_over_limit {
            agg.still_over_limit += 1;
        }
        if !m.still_over_limit || cfg.save_over_limit {
            writeln!(out_file, "{updated}").map_err(|e| e.to_string())?;
        }
        agg.per_trajectory.push(m);
    }
    out_file.sync_all().map_err(|e| e.to_string())?;

    let metrics_path = output_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(&cfg.metrics_output_file);
    let metrics_json = serde_json::to_string_pretty(&agg).map_err(|e| e.to_string())?;
    let mut mf = File::create(&metrics_path).map_err(|e| e.to_string())?;
    mf.write_all(metrics_json.as_bytes())
        .map_err(|e| e.to_string())?;
    mf.sync_all().map_err(|e| e.to_string())?;

    Ok(agg)
}
