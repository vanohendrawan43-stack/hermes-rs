//! Core `delegation` toolset: `delegate_task` wired to `hermes_types::traits::SubagentRunner`.

use std::sync::Arc;

use async_trait::async_trait;
use futures::future::join_all;
use hermes_types::Result;
use hermes_types::traits::{SubagentRunner, SubagentTaskRequest, Tool, ToolContext};
use hermes_types::wire::{ToolDefinition, ToolResult};
use serde_json::{Value, json};

/// `delegate_task` tool: spawn one or more isolated child subagents via `SubagentRunner`.
pub struct DelegateTaskTool {
    runner: Option<Arc<dyn SubagentRunner>>,
}

impl DelegateTaskTool {
    pub fn new(runner: Option<Arc<dyn SubagentRunner>>) -> Self {
        Self { runner }
    }
}

fn parse_task_request(val: &Value) -> std::result::Result<SubagentTaskRequest, String> {
    let goal = val
        .get("goal")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "each delegated task requires a non-empty `goal`".to_string())?;
    Ok(SubagentTaskRequest {
        goal: goal.to_string(),
        context: val
            .get("context")
            .and_then(Value::as_str)
            .map(str::to_string),
        toolsets: val.get("toolsets").and_then(Value::as_array).map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        }),
        model: val.get("model").and_then(Value::as_str).map(str::to_string),
        role: val.get("role").and_then(Value::as_str).map(str::to_string),
        background: val
            .get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        use_worktree: val
            .get("use_worktree")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        output_schema: val.get("output_schema").cloned(),
    })
}

#[async_trait]
impl Tool for DelegateTaskTool {
    fn name(&self) -> &str {
        "delegate_task"
    }

    fn toolset(&self) -> &str {
        "delegation"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "delegate_task".to_string(),
            description: "Spawn one or more isolated subagents with their own conversation and toolset, returning their summaries.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "goal": { "type": "string", "description": "Single task goal (shorthand for tasks=[{goal, ...}])" },
                    "context": { "type": "string", "description": "Context passed to the subagent" },
                    "toolsets": { "type": "array", "items": { "type": "string" } },
                    "tasks": {
                        "type": "array",
                        "description": "List of independent subagent tasks to execute in parallel",
                        "items": {
                            "type": "object",
                            "properties": {
                                "goal": { "type": "string" },
                                "context": { "type": "string" },
                                "toolsets": { "type": "array", "items": { "type": "string" } },
                                "model": { "type": "string" },
                                "role": { "type": "string" },
                                "use_worktree": { "type": "boolean" }
                            },
                            "required": ["goal"]
                        }
                    }
                }
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolResult> {
        let Some(runner) = &self.runner else {
            return Ok(ToolResult::error(
                "delegate_task is not configured in this runtime",
            ));
        };

        let requests: Vec<SubagentTaskRequest> =
            if let Some(arr) = args.get("tasks").and_then(Value::as_array) {
                if arr.is_empty() {
                    return Ok(ToolResult::error("`tasks` array must not be empty"));
                }
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    match parse_task_request(item) {
                        Ok(req) => out.push(req),
                        Err(e) => return Ok(ToolResult::error(e)),
                    }
                }
                out
            } else {
                match parse_task_request(&args) {
                    Ok(req) => vec![req],
                    Err(e) => return Ok(ToolResult::error(e)),
                }
            };

        let futs = requests.into_iter().map(|req| {
            let runner = Arc::clone(runner);
            let ctx = ctx.clone();
            async move { runner.delegate_task(req, &ctx).await }
        });
        let outcomes = join_all(futs).await;

        let mut results = Vec::with_capacity(outcomes.len());
        let mut any_error = false;
        for outcome in outcomes {
            match outcome {
                Ok(res) => {
                    if !res.completed || res.error.is_some() {
                        any_error = true;
                    }
                    results.push(serde_json::to_value(res)?);
                }
                Err(err) => {
                    any_error = true;
                    results.push(json!({
                        "completed": false,
                        "error": err.to_string(),
                    }));
                }
            }
        }

        let payload = json!({
            "results": results,
            "all_completed": !any_error,
        })
        .to_string();
        if any_error {
            Ok(ToolResult::error(payload))
        } else {
            Ok(ToolResult::text(payload))
        }
    }
}
