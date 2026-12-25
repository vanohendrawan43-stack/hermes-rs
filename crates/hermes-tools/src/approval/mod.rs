//! Unified `HermesApprovalGate` implementing `hermes_types::traits::ApprovalGate`:
//! - Hardline unconditional blocklist floor (never bypassed by `--yolo` or `mode=off`)
//! - Modes: `manual`, `smart` (guardian LLM via `AuxiliaryLlm` + circuit breaker), `off`, `preapproved`, `yolo`
//! - Per-tool `ToolPolicy` (`approvals.tools` fnmatch globs, `deny > ask > allow`, fail-closed)
//! - Session & permanent command/invocation grants
//! - Write approval scanning via `hermes_memory::files::scan_memory_content`

pub mod detection;
pub mod policy;

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use hermes_memory::files::scan_memory_content;
use hermes_types::Result;
use hermes_types::config::ApprovalsConfig;
use hermes_types::traits::{
    ApprovalDecision, ApprovalGate, AuxiliaryLlm, AuxiliaryLlmRequest, ToolContext,
};
use hermes_types::wire::Message;
use parking_lot::Mutex;
use serde_json::Value;

use crate::approval::detection::{CommandRisk, classify_command};
use crate::approval::policy::{PolicyVerb, ToolPolicy, invocation_grant_key};

const SMART_CIRCUIT_BREAKER_THRESHOLD: usize = 3;

/// Approval operating mode (`approvals.mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalMode {
    Manual,
    Smart,
    Off,
    Preapproved,
    Yolo,
}

impl ApprovalMode {
    pub fn parse_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "smart" => Self::Smart,
            "off" => Self::Off,
            "preapproved" => Self::Preapproved,
            "yolo" => Self::Yolo,
            _ => Self::Manual,
        }
    }
}

/// Interactive prompt callback for `Manual` / `Ask` decisions (CLI/TUI/Gateway).
#[async_trait]
pub trait InteractivePrompter: Send + Sync {
    async fn prompt(&self, title: &str, detail: &str) -> ApprovalDecision;
}

/// Production approval gate (`approval/gate.py`, `smart.py`, `tool_policy.py`, `write_approval.py`).
pub struct HermesApprovalGate {
    mode: Mutex<ApprovalMode>,
    tool_policy: ToolPolicy,
    permanent_allow: Mutex<HashSet<String>>,
    permanent_deny: Mutex<HashSet<String>>,
    session_grants: Mutex<HashSet<String>>,
    auxiliary_llm: Option<Arc<dyn AuxiliaryLlm>>,
    prompter: Option<Arc<dyn InteractivePrompter>>,
    smart_consecutive_denials: AtomicUsize,
}

impl HermesApprovalGate {
    pub fn from_config(
        cfg: &ApprovalsConfig,
        auxiliary_llm: Option<Arc<dyn AuxiliaryLlm>>,
        prompter: Option<Arc<dyn InteractivePrompter>>,
    ) -> Self {
        let mode = cfg
            .mode
            .as_deref()
            .map(ApprovalMode::parse_str)
            .unwrap_or(ApprovalMode::Manual);
        Self {
            mode: Mutex::new(mode),
            tool_policy: ToolPolicy::compile(&cfg.tools),
            permanent_allow: Mutex::new(cfg.command_allowlist.iter().cloned().collect()),
            permanent_deny: Mutex::new(cfg.command_denylist.iter().cloned().collect()),
            session_grants: Mutex::new(HashSet::new()),
            auxiliary_llm,
            prompter,
            smart_consecutive_denials: AtomicUsize::new(0),
        }
    }

    pub fn set_mode(&self, mode: ApprovalMode) {
        *self.mode.lock() = mode;
    }

    pub fn mode(&self) -> ApprovalMode {
        *self.mode.lock()
    }

    pub fn grant_session(&self, key: impl Into<String>) {
        self.session_grants.lock().insert(key.into());
    }

    pub fn grant_always(&self, key: impl Into<String>) {
        self.permanent_allow.lock().insert(key.into());
    }

    async fn ask_smart_guardian(&self, command: &str, reason: &str) -> Option<ApprovalDecision> {
        // Circuit breaker: after 3 consecutive smart denials, stop auto-approving and fall back to manual/deny.
        if self.smart_consecutive_denials.load(Ordering::Relaxed) >= SMART_CIRCUIT_BREAKER_THRESHOLD
        {
            return None;
        }
        let aux = self.auxiliary_llm.as_ref()?;
        let req = AuxiliaryLlmRequest {
            task: "smart_approval".to_string(),
            messages: vec![
                Message::system(
                    "You are a security guardian reviewing a potentially dangerous shell command. Reply ONLY with ALLOW or DENY followed by a brief reason.",
                ),
                Message::user(format!("Command: {command}\nFlagged reason: {reason}")),
            ],
            model_override: None,
            temperature: Some(0.0),
            max_tokens: Some(64),
        };
        match aux.call_llm(req).await {
            Ok(msg) => {
                let text = msg
                    .content
                    .as_ref()
                    .map(|c| c.as_text())
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                if text.to_ascii_uppercase().starts_with("ALLOW") {
                    self.smart_consecutive_denials.store(0, Ordering::Relaxed);
                    Some(ApprovalDecision::Allow)
                } else {
                    self.smart_consecutive_denials
                        .fetch_add(1, Ordering::Relaxed);
                    Some(ApprovalDecision::Deny {
                        reason: format!("smart guardian denied: {text}"),
                    })
                }
            }
            Err(_) => {
                self.smart_consecutive_denials
                    .fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    async fn ask_human_or_deny(
        &self,
        title: &str,
        detail: &str,
        grant_key: &str,
    ) -> ApprovalDecision {
        if let Some(ref prompter) = self.prompter {
            let decision = prompter.prompt(title, detail).await;
            match decision {
                ApprovalDecision::AllowSession => {
                    self.grant_session(grant_key.to_owned());
                    ApprovalDecision::AllowSession
                }
                ApprovalDecision::AllowAlways => {
                    self.grant_always(grant_key.to_owned());
                    ApprovalDecision::AllowAlways
                }
                other => other,
            }
        } else {
            ApprovalDecision::Deny {
                reason: format!("approval required ({title}): {detail}"),
            }
        }
    }
}

#[async_trait]
impl ApprovalGate for HermesApprovalGate {
    async fn check_command(&self, command: &str, ctx: &ToolContext) -> Result<ApprovalDecision> {
        // 1. Hardline floor: NEVER bypassed by yolo, off, allowlist, or smart guardian!
        let risk = classify_command(command);
        if let CommandRisk::HardlineBlocked { reason } = risk {
            return Ok(ApprovalDecision::Deny {
                reason: format!("HARDLINE BLOCKED: {reason}"),
            });
        }

        // 2. Permanent user denylist
        if self.permanent_deny.lock().contains(command) {
            return Ok(ApprovalDecision::Deny {
                reason: "command matches permanent denylist".to_string(),
            });
        }

        // 3. Permanent / session allowlists
        if self.permanent_allow.lock().contains(command)
            || self.session_grants.lock().contains(command)
        {
            return Ok(ApprovalDecision::Allow);
        }

        let CommandRisk::Dangerous { reason } = risk else {
            return Ok(ApprovalDecision::Allow);
        };

        // 4. Subagent non-interactive safety default
        if ctx.is_subagent {
            return Ok(ApprovalDecision::Deny {
                reason: format!("subagent auto-denied dangerous command: {reason}"),
            });
        }

        let mode = *self.mode.lock();
        match mode {
            ApprovalMode::Yolo | ApprovalMode::Off => Ok(ApprovalDecision::Allow),
            ApprovalMode::Preapproved => Ok(ApprovalDecision::Deny {
                reason: format!("preapproved-only mode refused dangerous command: {reason}"),
            }),
            ApprovalMode::Smart => {
                if let Some(decision) = self.ask_smart_guardian(command, &reason).await {
                    return Ok(decision);
                }
                Ok(self
                    .ask_human_or_deny("Dangerous Command", &reason, command)
                    .await)
            }
            ApprovalMode::Manual => Ok(self
                .ask_human_or_deny("Dangerous Command", &reason, command)
                .await),
        }
    }

    async fn check_tool(
        &self,
        tool_name: &str,
        args: &Value,
        _ctx: &ToolContext,
    ) -> Result<ApprovalDecision> {
        let eval = match self.tool_policy.evaluate(tool_name, args) {
            Ok(v) => v,
            Err(fail_closed) => {
                return Ok(ApprovalDecision::Deny {
                    reason: fail_closed,
                });
            }
        };

        let Some((verb, rule_key)) = eval else {
            return Ok(ApprovalDecision::Allow);
        };

        let grant_key = invocation_grant_key(tool_name, args);
        match verb {
            PolicyVerb::Allow => Ok(ApprovalDecision::Allow),
            PolicyVerb::Deny => Ok(ApprovalDecision::Deny {
                reason: format!("blocked by approvals.tools rule '{rule_key}'"),
            }),
            PolicyVerb::Ask => {
                if self.session_grants.lock().contains(&grant_key)
                    || self.permanent_allow.lock().contains(&grant_key)
                {
                    return Ok(ApprovalDecision::Allow);
                }
                let detail = format!("tool '{tool_name}' matched rule '{rule_key}'");
                Ok(self
                    .ask_human_or_deny("Tool Policy Approval", &detail, &grant_key)
                    .await)
            }
        }
    }

    async fn check_write(
        &self,
        target: &str,
        content: &str,
        _ctx: &ToolContext,
    ) -> Result<ApprovalDecision> {
        if let Some(threat) = scan_memory_content(content) {
            return Ok(ApprovalDecision::Deny {
                reason: format!("write to '{target}' rejected: {threat}"),
            });
        }
        Ok(ApprovalDecision::Allow)
    }
}
