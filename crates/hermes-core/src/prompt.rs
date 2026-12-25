//! 3-tier system prompt assembly (`stable` / `context` / `volatile`) mirrored
//! from `agent/system_prompt.py` & `agent/prompt_builder.py`.
//!
//! Built once per session and cached across turns (rebuilt only on context
//! compaction) so upstream KV prefix caches stay warm.

use hermes_memory::files::{MemoryStore, MemoryTarget};
use hermes_memory::skills::{SkillEntry, build_skills_system_prompt};
use std::collections::BTreeMap;

pub const DEFAULT_AGENT_IDENTITY: &str = "You are Hermes Agent, an autonomous AI assistant built by Nous Research. You think carefully, use your tools methodically, and verify your work before concluding.";

/// Inputs to the 3-tier system prompt assembler.
#[derive(Debug, Clone, Default)]
pub struct SystemPromptInputs {
    /// Tier 1 (`stable`): `SOUL.md` or `DEFAULT_AGENT_IDENTITY` + operational guidance + platform hints.
    pub soul_md: Option<String>,
    pub platform_hint: Option<String>,
    pub extra_stable_guidance: Vec<String>,

    /// Tier 2 (`context`): workspace snapshot, caller `system_message`, AGENTS.md/CLAUDE.md context files.
    pub workspace_snapshot: Option<String>,
    pub caller_system_message: Option<String>,
    pub context_files: Vec<(String, String)>,

    /// Tier 3 (`volatile`): skills index, frozen `MEMORY.md`/`USER.md` blocks, external memory block, timestamp.
    pub external_memory_block: Option<String>,
    pub timestamp_line: Option<String>,
    pub index_desc_limit: usize,
}

/// Assembled 3-tier system prompt with cached full text.
#[derive(Debug, Clone)]
pub struct SystemPromptBuilder {
    cached: Option<String>,
}

impl Default for SystemPromptBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemPromptBuilder {
    pub fn new() -> Self {
        Self { cached: None }
    }

    /// Invalidate cached prompt (called ONLY on context compaction or explicit reset).
    pub fn invalidate(&mut self) {
        self.cached = None;
    }

    /// Build or return the cached 3-tier system prompt (`stable` + `context` + `volatile` joined by `\n\n`).
    pub fn get_or_build(
        &mut self,
        inputs: &SystemPromptInputs,
        memory_store: Option<&MemoryStore>,
        skills: Option<&BTreeMap<String, SkillEntry>>,
    ) -> String {
        if let Some(ref cached) = self.cached {
            return cached.clone();
        }
        let built = assemble_three_tier_prompt(inputs, memory_store, skills);
        self.cached = Some(built.clone());
        built
    }
}

/// Pure assembly of the 3-tier system prompt.
pub fn assemble_three_tier_prompt(
    inputs: &SystemPromptInputs,
    memory_store: Option<&MemoryStore>,
    skills: Option<&BTreeMap<String, SkillEntry>>,
) -> String {
    let mut sections: Vec<String> = Vec::new();

    // ── Tier 1: Stable ──────────────────────────────────────────────────────
    let identity = inputs
        .soul_md
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(DEFAULT_AGENT_IDENTITY);
    sections.push(identity.to_owned());

    for g in &inputs.extra_stable_guidance {
        if !g.trim().is_empty() {
            sections.push(g.trim().to_owned());
        }
    }
    if let Some(ref hint) = inputs.platform_hint
        && !hint.trim().is_empty()
    {
        sections.push(hint.trim().to_owned());
    }

    // ── Tier 2: Context ─────────────────────────────────────────────────────
    if let Some(ref ws) = inputs.workspace_snapshot
        && !ws.trim().is_empty()
    {
        sections.push(ws.trim().to_owned());
    }
    if let Some(ref caller) = inputs.caller_system_message
        && !caller.trim().is_empty()
    {
        sections.push(caller.trim().to_owned());
    }
    for (filename, body) in &inputs.context_files {
        if !body.trim().is_empty() {
            sections.push(format!("# Context File: {filename}\n\n{}", body.trim()));
        }
    }

    // ── Tier 3: Volatile (frozen at session start for KV cache stability) ───
    if let Some(skill_map) = skills {
        let limit = if inputs.index_desc_limit == 0 {
            60
        } else {
            inputs.index_desc_limit
        };
        let idx = build_skills_system_prompt(skill_map, limit);
        if !idx.is_empty() {
            sections.push(idx);
        }
    }
    if let Some(store) = memory_store {
        let mem_block = store.format_for_system_prompt(MemoryTarget::Memory);
        if !mem_block.is_empty() {
            sections.push(mem_block.to_owned());
        }
        let user_block = store.format_for_system_prompt(MemoryTarget::User);
        if !user_block.is_empty() {
            sections.push(user_block.to_owned());
        }
    }
    if let Some(ref ext) = inputs.external_memory_block
        && !ext.trim().is_empty()
    {
        sections.push(ext.trim().to_owned());
    }
    if let Some(ref ts) = inputs.timestamp_line
        && !ts.trim().is_empty()
    {
        sections.push(ts.trim().to_owned());
    }

    sections.join("\n\n")
}
