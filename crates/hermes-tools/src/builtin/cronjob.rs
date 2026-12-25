//! `cronjob` toolset: `cronjob_manage` wired to `hermes_types::traits::CronStore`.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use hermes_types::Result;
use hermes_types::traits::{CronJobRecord, CronStore, Tool, ToolContext};
use hermes_types::wire::{ToolDefinition, ToolResult};
use serde_json::{Value, json};
use uuid::Uuid;

/// `cronjob_manage` tool (list, get, create, edit/update, pause, resume, remove/delete).
pub struct CronjobManageTool {
    store: Option<Arc<dyn CronStore>>,
}

impl CronjobManageTool {
    pub fn new(store: Option<Arc<dyn CronStore>>) -> Self {
        Self { store }
    }
}

#[async_trait]
impl Tool for CronjobManageTool {
    fn name(&self) -> &str {
        "cronjob_manage"
    }

    fn toolset(&self) -> &str {
        "cronjob"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "cronjob_manage".to_string(),
            description:
                "Create, list, inspect, edit, pause, resume, or remove scheduled cron jobs."
                    .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "get", "create", "edit", "update", "pause", "resume", "remove", "delete"]
                    },
                    "job_id": { "type": "string", "description": "Target cron job ID" },
                    "name": { "type": "string", "description": "Human-friendly job name" },
                    "schedule": { "type": "string", "description": "Cron expression, duration (e.g. '30m'), or ISO timestamp" },
                    "prompt": { "type": "string", "description": "Prompt to run when the job fires" },
                    "timezone": { "type": "string", "description": "Optional IANA timezone" },
                    "deliver": { "description": "Optional delivery target configuration" }
                },
                "required": ["action"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolResult> {
        if ctx.is_subagent {
            return Ok(ToolResult::error(
                "cronjob_manage is not available inside delegated subagents",
            ));
        }
        let Some(store) = &self.store else {
            return Ok(ToolResult::error(
                "cronjob_manage is not configured (no CronStore attached)",
            ));
        };
        let Some(action) = args.get("action").and_then(Value::as_str) else {
            return Ok(ToolResult::error("missing required parameter `action`"));
        };

        match action {
            "list" => {
                let jobs = store.list_jobs().await?;
                Ok(ToolResult::text(
                    json!({ "count": jobs.len(), "jobs": jobs }).to_string(),
                ))
            }
            "get" => {
                let Some(id) = args.get("job_id").and_then(Value::as_str) else {
                    return Ok(ToolResult::error("missing required parameter `job_id`"));
                };
                match store.get_job(id).await? {
                    Some(job) => Ok(ToolResult::text(serde_json::to_string(&job)?)),
                    None => Ok(ToolResult::error(format!("cron job '{id}' not found"))),
                }
            }
            "create" => {
                let Some(schedule) = args
                    .get("schedule")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return Ok(ToolResult::error("missing required parameter `schedule`"));
                };
                let Some(prompt) = args
                    .get("prompt")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return Ok(ToolResult::error("missing required parameter `prompt`"));
                };
                let id = args
                    .get("job_id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        format!("job_{}", &Uuid::new_v4().simple().to_string()[..8])
                    });
                let record = CronJobRecord {
                    id,
                    name: args.get("name").and_then(Value::as_str).map(str::to_string),
                    schedule: schedule.to_string(),
                    prompt: prompt.to_string(),
                    enabled: true,
                    timezone: args
                        .get("timezone")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    deliver: args.get("deliver").cloned(),
                    next_run_at: None,
                    extra: BTreeMap::new(),
                };
                let saved = store.upsert_job(record).await?;
                Ok(ToolResult::text(
                    json!({ "status": "created", "job": saved }).to_string(),
                ))
            }
            "edit" | "update" => {
                let Some(id) = args.get("job_id").and_then(Value::as_str) else {
                    return Ok(ToolResult::error("missing required parameter `job_id`"));
                };
                let Some(mut job) = store.get_job(id).await? else {
                    return Ok(ToolResult::error(format!("cron job '{id}' not found")));
                };
                if let Some(name) = args.get("name").and_then(Value::as_str) {
                    job.name = Some(name.to_string());
                }
                if let Some(schedule) = args.get("schedule").and_then(Value::as_str) {
                    job.schedule = schedule.to_string();
                }
                if let Some(prompt) = args.get("prompt").and_then(Value::as_str) {
                    job.prompt = prompt.to_string();
                }
                if let Some(tz) = args.get("timezone").and_then(Value::as_str) {
                    job.timezone = Some(tz.to_string());
                }
                if let Some(deliver) = args.get("deliver") {
                    job.deliver = Some(deliver.clone());
                }
                let saved = store.upsert_job(job).await?;
                Ok(ToolResult::text(
                    json!({ "status": "updated", "job": saved }).to_string(),
                ))
            }
            "pause" | "resume" => {
                let Some(id) = args.get("job_id").and_then(Value::as_str) else {
                    return Ok(ToolResult::error("missing required parameter `job_id`"));
                };
                let Some(mut job) = store.get_job(id).await? else {
                    return Ok(ToolResult::error(format!("cron job '{id}' not found")));
                };
                job.enabled = action == "resume";
                let saved = store.upsert_job(job).await?;
                Ok(ToolResult::text(
                    json!({
                        "status": if saved.enabled { "resumed" } else { "paused" },
                        "job": saved,
                    })
                    .to_string(),
                ))
            }
            "remove" | "delete" => {
                let Some(id) = args.get("job_id").and_then(Value::as_str) else {
                    return Ok(ToolResult::error("missing required parameter `job_id`"));
                };
                let removed = store.delete_job(id).await?;
                if removed {
                    Ok(ToolResult::text(
                        json!({ "status": "removed", "job_id": id }).to_string(),
                    ))
                } else {
                    Ok(ToolResult::error(format!("cron job '{id}' not found")))
                }
            }
            other => Ok(ToolResult::error(format!(
                "unknown cronjob_manage action '{other}'"
            ))),
        }
    }
}
