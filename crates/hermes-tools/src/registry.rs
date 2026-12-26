//! Scoped `ToolRegistry` implementing `hermes_types::traits::ToolDispatcher`
//! mirrored from `tools/registry.py`, `tools/schemas.py`, and `tools/calls.py`:
//! - 30s TTL cache for `Tool::is_available()` (`check_fn`)
//! - Cross-toolset override guard
//! - Schema sanitization + Tool Search deferral bridge (`tool_search`/`tool_describe`/`tool_call`)
//! - Argument coercion + legacy alias resolution
//! - `ApprovalGate` enforcement + parallel path-scoped batch execution

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hermes_types::traits::{
    ApprovalGate, RuntimeTelemetryEvent, TelemetrySink, Tool, ToolContext, ToolDispatcher,
};
use hermes_types::wire::{ToolCall, ToolDefinition, ToolResult};
use hermes_types::{HermesError, Result};
use parking_lot::RwLock;
use serde_json::Value;

use crate::arg_coercion::{
    TOOL_CALL_NAME, TOOL_DESCRIBE_NAME, TOOL_SEARCH_NAME, coerce_tool_args,
    normalize_tool_call_entries,
};
use crate::deferral::{bridge_tool_definitions, execute_tool_describe, execute_tool_search};
use crate::executor::{
    BatchSegment, plan_tool_batch_segments, run_parallel_indices, run_tool_bounded,
};
use crate::schemas::sanitize_tool_schemas;
use crate::toolsets::{resolve_legacy_alias, select_tool_names};

const AVAILABILITY_CACHE_TTL: Duration = Duration::from_secs(30);

struct RegisteredTool {
    tool: Arc<dyn Tool>,
    deferred: bool,
}

/// Thread-safe tool registry and `ToolDispatcher` implementation.
pub struct ToolRegistry {
    tools: RwLock<HashMap<String, RegisteredTool>>,
    dynamic_toolsets: RwLock<BTreeMap<String, Vec<String>>>,
    availability_cache: RwLock<HashMap<String, (bool, Instant)>>,
    approval_gate: RwLock<Option<Arc<dyn ApprovalGate>>>,
    telemetry: RwLock<Option<Arc<dyn TelemetrySink>>>,
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self {
            tools: RwLock::new(HashMap::new()),
            dynamic_toolsets: RwLock::new(BTreeMap::new()),
            availability_cache: RwLock::new(HashMap::new()),
            approval_gate: RwLock::new(None),
            telemetry: RwLock::new(None),
        }
    }

    pub fn set_approval_gate(&self, gate: Arc<dyn ApprovalGate>) {
        *self.approval_gate.write() = Some(gate);
    }

    pub fn set_telemetry(&self, sink: Arc<dyn TelemetrySink>) {
        *self.telemetry.write() = Some(sink);
    }

    /// Register a tool. Rejects cross-toolset shadowing unless `allow_override == true`.
    pub fn register(
        &self,
        tool: Arc<dyn Tool>,
        deferred: bool,
        allow_override: bool,
    ) -> Result<()> {
        let name = tool.name().to_owned();
        let toolset = tool.toolset().to_owned();
        let mut map = self.tools.write();
        if let Some(existing) = map.get(&name)
            && !allow_override
            && existing.tool.toolset() != toolset
        {
            return Err(HermesError::Validation(format!(
                "tool '{name}' already registered under toolset '{}' (cannot shadow from '{toolset}')",
                existing.tool.toolset()
            )));
        }
        map.insert(name.clone(), RegisteredTool { tool, deferred });
        self.availability_cache.write().remove(&name);

        let mut dyn_ts = self.dynamic_toolsets.write();
        let list = dyn_ts.entry(toolset).or_default();
        if !list.contains(&name) {
            list.push(name);
        }
        Ok(())
    }

    /// Clear the 30s availability TTL cache (e.g. after `/reload`).
    pub fn invalidate_availability_cache(&self) {
        self.availability_cache.write().clear();
    }

    async fn check_available_cached(&self, name: &str, tool: &Arc<dyn Tool>) -> bool {
        if let Some((cached, ts)) = self.availability_cache.read().get(name).copied()
            && ts.elapsed() < AVAILABILITY_CACHE_TTL
        {
            return cached;
        }
        let avail = tool.is_available().await;
        self.availability_cache
            .write()
            .insert(name.to_owned(), (avail, Instant::now()));
        avail
    }

    fn get_deferred_definitions(&self) -> Vec<ToolDefinition> {
        let map = self.tools.read();
        let mut defs: Vec<ToolDefinition> = map
            .values()
            .filter(|e| e.deferred)
            .map(|e| e.tool.definition())
            .collect();
        defs.sort_by(|a, b| a.name.cmp(&b.name));
        sanitize_tool_schemas(defs)
    }

    async fn dispatch_inner(
        &self,
        raw_name: &str,
        raw_args: Value,
        ctx: &ToolContext,
    ) -> Result<ToolResult> {
        let name = resolve_legacy_alias(raw_name);

        // Inline Tool Search bridge tools
        if name == TOOL_SEARCH_NAME {
            let deferred = self.get_deferred_definitions();
            return Ok(execute_tool_search(&raw_args, &deferred));
        }
        if name == TOOL_DESCRIBE_NAME {
            let deferred = self.get_deferred_definitions();
            return Ok(execute_tool_describe(&raw_args, &deferred));
        }
        if name == TOOL_CALL_NAME {
            let entries = match normalize_tool_call_entries(&raw_args) {
                Ok(e) => e,
                Err(msg) => return Ok(ToolResult::error(msg)),
            };
            let mut outputs = Vec::with_capacity(entries.len());
            for entry in entries {
                let res =
                    Box::pin(self.dispatch_inner(&entry.name, Value::Object(entry.arguments), ctx))
                        .await?;
                outputs.push(serde_json::json!({
                    "name": entry.name,
                    "is_error": res.is_error,
                    "content": res.content.as_text(),
                }));
            }
            return Ok(ToolResult::text(
                serde_json::to_string_pretty(&outputs).unwrap_or_else(|_| "[]".to_string()),
            ));
        }

        let tool = {
            let map = self.tools.read();
            map.get(name).map(|e| e.tool.clone())
        };
        let Some(tool) = tool else {
            return Ok(ToolResult::error(format!("unknown tool '{name}'")));
        };

        let def = tool.definition();
        let coerced = coerce_tool_args(raw_args, &def.parameters);

        // Per-tool ApprovalGate policy check on FINAL coerced arguments.
        let gate = self.approval_gate.read().clone();
        if let Some(gate) = gate {
            let decision = gate.check_tool(name, &coerced, ctx).await?;
            if !decision.is_allowed() {
                let reason = match decision {
                    hermes_types::traits::ApprovalDecision::Deny { reason } => reason,
                    _ => "denied by approval policy".to_string(),
                };
                return Ok(ToolResult::error(reason));
            }
        }

        Ok(run_tool_bounded(tool, coerced, ctx).await)
    }
}

#[async_trait]
impl ToolDispatcher for ToolRegistry {
    async fn get_definitions(&self, enabled_toolsets: &[String]) -> Result<Vec<ToolDefinition>> {
        let dyn_ts = self.dynamic_toolsets.read().clone();
        let allowed: HashSet<String> = select_tool_names(enabled_toolsets, &[], &dyn_ts);

        let candidates: Vec<(String, Arc<dyn Tool>, bool)> = {
            let map = self.tools.read();
            map.iter()
                .filter(|(name, entry)| {
                    enabled_toolsets.is_empty()
                        || allowed.contains(name.as_str())
                        || enabled_toolsets.iter().any(|ts| ts == entry.tool.toolset())
                })
                .map(|(n, e)| (n.clone(), e.tool.clone(), e.deferred))
                .collect()
        };

        let mut direct_defs = Vec::new();
        let mut has_deferred = false;

        for (name, tool, deferred) in candidates {
            if !self.check_available_cached(&name, &tool).await {
                continue;
            }
            if deferred {
                has_deferred = true;
            } else {
                direct_defs.push(tool.definition());
            }
        }

        direct_defs.sort_by(|a, b| a.name.cmp(&b.name));
        if has_deferred {
            direct_defs.extend(bridge_tool_definitions());
        }
        Ok(sanitize_tool_schemas(direct_defs))
    }

    async fn dispatch(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let started = Instant::now();
        let parsed: Value = serde_json::from_str(&call.function.arguments)
            .unwrap_or_else(|_| Value::Object(serde_json::Map::new()));
        let res = self.dispatch_inner(&call.function.name, parsed, ctx).await;
        if let Some(sink) = self.telemetry.read().clone() {
            let ok = res.as_ref().is_ok_and(|r| !r.is_error);
            sink.emit(RuntimeTelemetryEvent {
                kind: "tool_call".to_string(),
                session_id: Some(ctx.session_id.clone()),
                detail: format!(
                    "tool={} status={}",
                    call.function.name,
                    if ok { "ok" } else { "error" }
                ),
                latency_ms: Some(started.elapsed().as_millis() as u64),
                cost_usd: None,
            });
        }
        res
    }

    async fn execute_batch(
        &self,
        calls: &[ToolCall],
        ctx: &ToolContext,
    ) -> Result<Vec<(String, ToolResult)>> {
        let segments = plan_tool_batch_segments(calls, |name| {
            let map = self.tools.read();
            map.get(name).is_some_and(|e| e.tool.is_parallel_safe())
        });

        let mut ordered_results: Vec<Option<(String, ToolResult)>> = vec![None; calls.len()];

        for seg in segments {
            match seg {
                BatchSegment::Sequential(indices) => {
                    for idx in indices {
                        let call = &calls[idx];
                        let res = self.dispatch(call, ctx).await?;
                        ordered_results[idx] = Some((call.id.clone(), res));
                    }
                }
                BatchSegment::Parallel(indices) => {
                    let pairs = run_parallel_indices(&indices, |idx| {
                        let call = &calls[idx];
                        async move {
                            self.dispatch(call, ctx)
                                .await
                                .unwrap_or_else(|e| ToolResult::error(e.to_string()))
                        }
                    })
                    .await;
                    for (idx, res) in pairs {
                        ordered_results[idx] = Some((calls[idx].id.clone(), res));
                    }
                }
            }
        }

        Ok(ordered_results
            .into_iter()
            .enumerate()
            .map(|(i, slot)| {
                slot.unwrap_or_else(|| {
                    (
                        calls[i].id.clone(),
                        ToolResult::error("missing tool result"),
                    )
                })
            })
            .collect())
    }
}
