//! Core `skills` toolset: `skills_list`, `skill_view` (L2/L3 + repeat-view dedup),
//! and `skill_manage` (atomic create/patch/write_file/remove_file/delete + `ApprovalGate::check_write`).

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use hermes_memory::skills::{
    SkillManageOp, SkillSearchRoot, SkillViewCache, apply_skill_manage, discover_skills,
};
use hermes_types::Result;
use hermes_types::traits::{ApprovalDecision, ApprovalGate, Tool, ToolContext};
use hermes_types::wire::{ToolDefinition, ToolResult};
use serde_json::{Value, json};

/// `skills_list` tool (Level 1 progressive disclosure).
pub struct SkillsListTool {
    roots: Vec<SkillSearchRoot>,
}

impl SkillsListTool {
    pub fn new(roots: Vec<SkillSearchRoot>) -> Self {
        Self { roots }
    }
}

#[async_trait]
impl Tool for SkillsListTool {
    fn name(&self) -> &str {
        "skills_list"
    }

    fn toolset(&self) -> &str {
        "skills"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "skills_list".to_string(),
            description: "List available skills (names, categories, descriptions), optionally filtered by category.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "category": { "type": "string", "description": "Optional category filter" }
                }
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolResult> {
        let cat_filter = args
            .get("category")
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase);
        let skills = match discover_skills(&self.roots) {
            Ok(s) => s,
            Err(e) => return Ok(ToolResult::error(e.to_string())),
        };
        let rows: Vec<Value> = skills
            .values()
            .filter(|s| {
                cat_filter
                    .as_deref()
                    .is_none_or(|c| s.category.eq_ignore_ascii_case(c))
            })
            .map(|s| {
                json!({
                    "name": s.name,
                    "category": s.category,
                    "description": s.description,
                    "tags": s.tags,
                    "linked_files": s.linked_files,
                })
            })
            .collect();
        Ok(ToolResult::text(
            json!({ "count": rows.len(), "skills": rows }).to_string(),
        ))
    }
}

/// `skill_view` tool (Level 2 `SKILL.md` + Level 3 support files + repeat-view dedup).
pub struct SkillViewTool {
    roots: Vec<SkillSearchRoot>,
    cache: Arc<SkillViewCache>,
}

impl SkillViewTool {
    pub fn new(roots: Vec<SkillSearchRoot>, cache: Arc<SkillViewCache>) -> Self {
        Self { roots, cache }
    }
}

#[async_trait]
impl Tool for SkillViewTool {
    fn name(&self) -> &str {
        "skill_view"
    }

    fn toolset(&self) -> &str {
        "skills"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "skill_view".to_string(),
            description: "Load a skill's full SKILL.md instructions (with repeat-view dedup) or a linked support file.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Skill name" },
                    "file_path": { "type": "string", "description": "Optional linked support file path (e.g. 'references/guide.md')" }
                },
                "required": ["name"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolResult> {
        let Some(name) = args.get("name").and_then(Value::as_str) else {
            return Ok(ToolResult::error("missing required parameter `name`"));
        };
        let skills = match discover_skills(&self.roots) {
            Ok(s) => s,
            Err(e) => return Ok(ToolResult::error(e.to_string())),
        };
        let Some(entry) = skills.get(name) else {
            return Ok(ToolResult::error(format!("skill '{name}' not found")));
        };

        if let Some(file_path) = args
            .get("file_path")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return match self.cache.view_support_file(entry, file_path) {
                Ok(content) => Ok(ToolResult::text(
                    json!({
                        "name": name,
                        "file_path": file_path,
                        "content": content,
                    })
                    .to_string(),
                )),
                Err(e) => Ok(ToolResult::error(e.to_string())),
            };
        }

        match self.cache.view_skill(entry, true) {
            Ok(val) => Ok(ToolResult::text(val.to_string())),
            Err(e) => Ok(ToolResult::error(e.to_string())),
        }
    }
}

/// `skill_manage` tool: atomic skill creation/patching/file management with `ApprovalGate::check_write`.
pub struct SkillManageTool {
    create_dir: PathBuf,
    enforce_guard: bool,
    approval_gate: Option<Arc<dyn ApprovalGate>>,
}

impl SkillManageTool {
    pub fn new(
        create_dir: PathBuf,
        enforce_guard: bool,
        approval_gate: Option<Arc<dyn ApprovalGate>>,
    ) -> Self {
        Self {
            create_dir,
            enforce_guard,
            approval_gate,
        }
    }
}

#[async_trait]
impl Tool for SkillManageTool {
    fn name(&self) -> &str {
        "skill_manage"
    }

    fn toolset(&self) -> &str {
        "skills"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "skill_manage".to_string(),
            description: "Create, patch, add/remove support files, or delete skills atomically."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["create", "patch", "write_file", "remove_file", "delete"]
                    },
                    "name": { "type": "string" },
                    "content": { "type": "string" },
                    "category": { "type": "string" },
                    "old_string": { "type": "string" },
                    "new_string": { "type": "string" },
                    "replace_all": { "type": "boolean" },
                    "file_path": { "type": "string" },
                    "file_content": { "type": "string" }
                },
                "required": ["action", "name"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolResult> {
        let op: SkillManageOp = match serde_json::from_value(args) {
            Ok(op) => op,
            Err(e) => return Ok(ToolResult::error(format!("invalid skill_manage args: {e}"))),
        };

        if let Some(gate) = &self.approval_gate {
            let (target, content) = match &op {
                SkillManageOp::Create { name, content, .. } => {
                    (format!("skill:{name}"), content.as_str())
                }
                SkillManageOp::Patch {
                    name, new_string, ..
                } => (format!("skill:{name}"), new_string.as_str()),
                SkillManageOp::WriteFile {
                    name,
                    file_path,
                    file_content,
                } => (format!("skill:{name}/{file_path}"), file_content.as_str()),
                SkillManageOp::RemoveFile { name, file_path } => {
                    (format!("skill:{name}/{file_path}"), "")
                }
                SkillManageOp::Delete { name } => (format!("skill:{name}"), ""),
            };
            if let ApprovalDecision::Deny { reason } =
                gate.check_write(&target, content, ctx).await?
            {
                return Ok(ToolResult::error(format!(
                    "skill_manage denied by approval gate: {reason}"
                )));
            }
        }

        match apply_skill_manage(&self.create_dir, &op, self.enforce_guard) {
            Ok(path) => Ok(ToolResult::text(
                json!({
                    "status": "ok",
                    "path": path.to_string_lossy(),
                })
                .to_string(),
            )),
            Err(e) => Ok(ToolResult::error(e.to_string())),
        }
    }
}
