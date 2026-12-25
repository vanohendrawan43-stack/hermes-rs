//! Parallel batch segment planner & executor mirrored 1:1 from
//! `agent/tool_executor.py` & `agent/tool_dispatch_helpers.py`:
//! - `_MAX_TOOL_WORKERS = 8` concurrency cap
//! - Default batch timeout `420s` (extended by per-tool `execution_timeout()`)
//! - Hard barriers (`NEVER_PARALLEL_TOOLS`: `clarify`, `manage_connections`, `manage_catalog`, `setup_beat`, `set_theme`)
//! - Path-scoped reader/writer admission (`read_file`/`search_files` run concurrently;
//!   `write_file`/`patch` conflict with any overlapping reader/writer on the same path)
//! - Ordered result landing preserving exact assistant `tool_calls` order

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use futures::future::join_all;
use hermes_types::traits::{Tool, ToolContext};
use hermes_types::wire::{ToolCall, ToolResult};
use tokio::sync::Semaphore;

use crate::toolsets::resolve_legacy_alias;

pub const MAX_TOOL_WORKERS: usize = 8;
pub const DEFAULT_CONCURRENT_TOOL_TIMEOUT: Duration = Duration::from_secs(420);

/// Hard-barrier tools that MUST always run alone in a sequential segment.
pub const NEVER_PARALLEL_TOOLS: &[&str] = &[
    "clarify",
    "manage_connections",
    "manage_catalog",
    "setup_beat",
    "set_theme",
];

/// Unscoped read-only tools safe for concurrent execution.
pub const PARALLEL_SAFE_TOOLS: &[&str] = &[
    "read_file",
    "search_files",
    "session_search",
    "skill_view",
    "skills_list",
    "vision_analyze",
    "web_extract",
    "web_search",
    "image_generate",
    "tool_search",
    "tool_describe",
];

/// A planned execution segment (`Parallel` runs concurrently up to `MAX_TOOL_WORKERS`;
/// `Sequential` runs strictly one-by-one).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchSegment {
    Parallel(Vec<usize>),
    Sequential(Vec<usize>),
}

/// Extract a normalized target path from file tool arguments for reader/writer conflict detection.
fn extract_target_path(call: &ToolCall) -> Option<String> {
    let val: serde_json::Value = serde_json::from_str(&call.function.arguments).ok()?;
    let raw = val
        .get("path")
        .or_else(|| val.get("file_path"))
        .or_else(|| val.get("target"))
        .and_then(serde_json::Value::as_str)?;
    Some(raw.trim().replace('\\', "/").to_ascii_lowercase())
}

fn is_path_writer(name: &str) -> bool {
    matches!(name, "write_file" | "patch")
}

fn is_path_reader(name: &str) -> bool {
    matches!(name, "read_file" | "search_files")
}

fn paths_overlap(a: &str, b: &str) -> bool {
    a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
}

/// Partition `calls` into contiguous `Parallel` and `Sequential` segments honoring:
/// 1. Hard barriers (`NEVER_PARALLEL_TOOLS`)
/// 2. Tool `is_parallel_safe()` / `PARALLEL_SAFE_TOOLS`
/// 3. Path-scoped reader/writer reservation (writers conflict with overlapping readers & writers)
pub fn plan_tool_batch_segments(
    calls: &[ToolCall],
    is_tool_parallel_safe: impl Fn(&str) -> bool,
) -> Vec<BatchSegment> {
    let mut segments: Vec<BatchSegment> = Vec::new();
    let mut current_parallel: Vec<usize> = Vec::new();
    let mut active_readers: HashSet<String> = HashSet::new();
    let mut active_writers: HashSet<String> = HashSet::new();

    let flush_parallel = |segs: &mut Vec<BatchSegment>,
                          cur: &mut Vec<usize>,
                          readers: &mut HashSet<String>,
                          writers: &mut HashSet<String>| {
        if !cur.is_empty() {
            if cur.len() == 1 {
                segs.push(BatchSegment::Sequential(std::mem::take(cur)));
            } else {
                segs.push(BatchSegment::Parallel(std::mem::take(cur)));
            }
            readers.clear();
            writers.clear();
        }
    };

    for (idx, call) in calls.iter().enumerate() {
        let name = resolve_legacy_alias(&call.function.name);

        if NEVER_PARALLEL_TOOLS.contains(&name) {
            flush_parallel(
                &mut segments,
                &mut current_parallel,
                &mut active_readers,
                &mut active_writers,
            );
            segments.push(BatchSegment::Sequential(vec![idx]));
            continue;
        }

        // Writer tools (`write_file`, `patch`) can only join a parallel wave if their target path
        // does not overlap with any active reader or writer in the current wave.
        if is_path_writer(name) {
            let target = extract_target_path(call);
            let conflicts = match target.as_deref() {
                None => true, // unknown target path -> fail safe to sequential
                Some(p) => {
                    active_readers.iter().any(|r| paths_overlap(p, r))
                        || active_writers.iter().any(|w| paths_overlap(p, w))
                }
            };
            if conflicts {
                flush_parallel(
                    &mut segments,
                    &mut current_parallel,
                    &mut active_readers,
                    &mut active_writers,
                );
                if let Some(p) = target {
                    active_writers.insert(p);
                    current_parallel.push(idx);
                } else {
                    segments.push(BatchSegment::Sequential(vec![idx]));
                }
            } else if let Some(p) = target {
                active_writers.insert(p);
                current_parallel.push(idx);
            }
            continue;
        }

        let parallel_ok = PARALLEL_SAFE_TOOLS.contains(&name) || is_tool_parallel_safe(name);
        if !parallel_ok {
            flush_parallel(
                &mut segments,
                &mut current_parallel,
                &mut active_readers,
                &mut active_writers,
            );
            segments.push(BatchSegment::Sequential(vec![idx]));
            continue;
        }

        if is_path_reader(name)
            && let Some(p) = extract_target_path(call)
        {
            if active_writers.iter().any(|w| paths_overlap(&p, w)) {
                flush_parallel(
                    &mut segments,
                    &mut current_parallel,
                    &mut active_readers,
                    &mut active_writers,
                );
            }
            active_readers.insert(p);
        }

        current_parallel.push(idx);
    }

    flush_parallel(
        &mut segments,
        &mut current_parallel,
        &mut active_readers,
        &mut active_writers,
    );

    segments
}

/// Execute a single tool call with timeout and cancellation awareness.
pub async fn run_tool_bounded(
    tool: Arc<dyn Tool>,
    args: serde_json::Value,
    ctx: &ToolContext,
) -> ToolResult {
    let timeout = tool
        .execution_timeout()
        .unwrap_or(DEFAULT_CONCURRENT_TOOL_TIMEOUT);
    tokio::select! {
        _ = ctx.cancel_token.cancelled() => ToolResult::error("tool execution cancelled"),
        res = tokio::time::timeout(timeout, tool.execute(args, ctx)) => {
            match res {
                Ok(Ok(out)) => out,
                Ok(Err(e)) => ToolResult::error(e.to_string()),
                Err(_) => ToolResult::error(format!("tool '{}' timed out after {}s", tool.name(), timeout.as_secs())),
            }
        }
    }
}

/// Execute a parallel segment with bounded concurrency (`MAX_TOOL_WORKERS`) while
/// returning results paired with their original call indices.
pub async fn run_parallel_indices<F, Fut>(indices: &[usize], run_one: F) -> Vec<(usize, ToolResult)>
where
    F: Fn(usize) -> Fut,
    Fut: std::future::Future<Output = ToolResult>,
{
    let sem = Arc::new(Semaphore::new(MAX_TOOL_WORKERS));
    let futs = indices.iter().copied().map(|idx| {
        let sem = sem.clone();
        let fut = run_one(idx);
        async move {
            let _permit = sem.acquire_owned().await;
            let res = fut.await;
            (idx, res)
        }
    });
    join_all(futs).await
}
