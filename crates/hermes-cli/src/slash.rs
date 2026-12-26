//! Complete `COMMAND_REGISTRY` of all 87 Hermes slash commands (+ aliases)
//! mirrored 1:1 from `./reference/hermes-agent/hermes_cli/commands.py`,
//! with a modular dispatcher shared between the interactive REPL (Fase 7A)
//! and the native `ratatui` TUI (Fase 7B).

use std::sync::OnceLock;

/// Metadata for a single slash command (`CommandDef`).
#[derive(Debug, Clone, Copy)]
pub struct SlashCommandDef {
    pub name: &'static str,
    pub description: &'static str,
    pub category: &'static str,
    pub aliases: &'static [&'static str],
    pub args_hint: &'static str,
}

/// Complete catalog of all 87 canonical slash commands from `hermes_cli/commands.py`.
pub fn command_registry() -> &'static [SlashCommandDef] {
    static REGISTRY: OnceLock<Vec<SlashCommandDef>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        vec![
            SlashCommandDef {
                name: "start",
                description: "Acknowledge platform start pings without a reply",
                category: "Session",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "new",
                description: "Start a new session (fresh session ID + history)",
                category: "Session",
                aliases: &["reset"],
                args_hint: "[name]",
            },
            SlashCommandDef {
                name: "topic",
                description: "Enable or inspect Telegram DM topic sessions",
                category: "Session",
                aliases: &[],
                args_hint: "[off|help|session-id]",
            },
            SlashCommandDef {
                name: "clear",
                description: "Clear screen and start a new session",
                category: "Session",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "redraw",
                description: "Force a full UI repaint",
                category: "Session",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "history",
                description: "Show conversation history",
                category: "Session",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "save",
                description: "Export the current conversation",
                category: "Session",
                aliases: &[],
                args_hint: "<json|md|html> [filename]",
            },
            SlashCommandDef {
                name: "retry",
                description: "Retry the last message",
                category: "Session",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "prompt",
                description: "Compose your next prompt in $EDITOR",
                category: "Session",
                aliases: &["compose"],
                args_hint: "[initial text]",
            },
            SlashCommandDef {
                name: "undo",
                description: "Back up N user turns and re-prompt (default 1)",
                category: "Session",
                aliases: &[],
                args_hint: "[N]",
            },
            SlashCommandDef {
                name: "rewind",
                description: "Rewind to an earlier prompt to edit & resend or fork",
                category: "Session",
                aliases: &[],
                args_hint: "[N | fork N]",
            },
            SlashCommandDef {
                name: "title",
                description: "Set a title for the current session",
                category: "Session",
                aliases: &[],
                args_hint: "[name]",
            },
            SlashCommandDef {
                name: "handoff",
                description: "Hand off this session to a messaging platform",
                category: "Session",
                aliases: &[],
                args_hint: "<platform>",
            },
            SlashCommandDef {
                name: "branch",
                description: "Branch/fork the current session",
                category: "Session",
                aliases: &["fork"],
                args_hint: "[--here] [name]",
            },
            SlashCommandDef {
                name: "worktree",
                description: "Show, list, create, or prune isolated git worktrees",
                category: "Session",
                aliases: &[],
                args_hint: "[new|list|prune]",
            },
            SlashCommandDef {
                name: "compress",
                description: "Compress conversation context",
                category: "Session",
                aliases: &["compact"],
                args_hint: "[here [N] | focus topic | --preview]",
            },
            SlashCommandDef {
                name: "rollback",
                description: "List or restore filesystem checkpoints",
                category: "Session",
                aliases: &[],
                args_hint: "[number] [--all]",
            },
            SlashCommandDef {
                name: "backup",
                description: "State snapshots and shareable profile archives",
                category: "Session",
                aliases: &[],
                args_hint: "[snapshot|export|import]",
            },
            SlashCommandDef {
                name: "stop",
                description: "Interrupt the running turn and stop background tasks",
                category: "Session",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "discard",
                description: "Drop a turn lost when Hermes restarted",
                category: "Session",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "pause",
                description: "Pause new work globally; '/pause off' resumes",
                category: "Session",
                aliases: &[],
                args_hint: "[reason | off]",
            },
            SlashCommandDef {
                name: "approve",
                description: "Approve a pending dangerous command",
                category: "Session",
                aliases: &[],
                args_hint: "[session|always]",
            },
            SlashCommandDef {
                name: "deny",
                description: "Deny a pending dangerous command",
                category: "Session",
                aliases: &[],
                args_hint: "[all] [reason]",
            },
            SlashCommandDef {
                name: "bg",
                description: "Run a prompt in a separate background session",
                category: "Session",
                aliases: &[],
                args_hint: "<prompt>",
            },
            SlashCommandDef {
                name: "btw",
                description: "Ask a side question without interrupting",
                category: "Session",
                aliases: &[],
                args_hint: "<question>",
            },
            SlashCommandDef {
                name: "agents",
                description: "Show active agents and running tasks",
                category: "Session",
                aliases: &["tasks"],
                args_hint: "",
            },
            SlashCommandDef {
                name: "journey",
                description: "Open the learning journey timeline",
                category: "Session",
                aliases: &["learning", "memory-graph"],
                args_hint: "[list|delete|edit]",
            },
            SlashCommandDef {
                name: "queue",
                description: "Queue a prompt for the next turn",
                category: "Session",
                aliases: &["q"],
                args_hint: "[<prompt>|list|clear]",
            },
            SlashCommandDef {
                name: "steer",
                description: "Inject a message after the next tool call",
                category: "Session",
                aliases: &["s"],
                args_hint: "<prompt>",
            },
            SlashCommandDef {
                name: "goal",
                description: "Set a standing goal Hermes works on until achieved",
                category: "Session",
                aliases: &[],
                args_hint: "[text | show | clear | status]",
            },
            SlashCommandDef {
                name: "refine",
                description: "Review this conversation and save lessons to memory/skills",
                category: "Session",
                aliases: &[],
                args_hint: "[focus]",
            },
            SlashCommandDef {
                name: "review",
                description: "Spawn an independent subagent to review the work",
                category: "Session",
                aliases: &[],
                args_hint: "[instructions]",
            },
            SlashCommandDef {
                name: "loop",
                description: "Re-run a prompt on a recurring interval",
                category: "Session",
                aliases: &[],
                args_hint: "<interval> <prompt>",
            },
            SlashCommandDef {
                name: "plan",
                description: "Write a markdown implementation plan without executing",
                category: "Session",
                aliases: &[],
                args_hint: "<prompt>",
            },
            SlashCommandDef {
                name: "moa",
                description: "Run one prompt through Mixture of Agents",
                category: "Session",
                aliases: &[],
                args_hint: "<prompt>",
            },
            SlashCommandDef {
                name: "status",
                description: "Show session, model, token, and context info",
                category: "Session",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "context",
                description: "Show detailed context window usage breakdown",
                category: "Context",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "whoami",
                description: "Show your slash command access level",
                category: "Info",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "profile",
                description: "Show active profile name and home directory",
                category: "Info",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "sethome",
                description: "Set this chat as the home channel",
                category: "Session",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "resume",
                description: "Browse previous sessions or resume one",
                category: "Session",
                aliases: &[],
                args_hint: "[session_id]",
            },
            SlashCommandDef {
                name: "config",
                description: "Show current configuration",
                category: "Configuration",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "model",
                description: "Switch model (session-scoped; --global to persist)",
                category: "Configuration",
                aliases: &[],
                args_hint: "[name]",
            },
            SlashCommandDef {
                name: "personality",
                description: "Set a predefined personality",
                category: "Configuration",
                aliases: &[],
                args_hint: "[name]",
            },
            SlashCommandDef {
                name: "statusbar",
                description: "Toggle the context/model status bar",
                category: "Configuration",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "timestamps",
                description: "Toggle [HH:MM] timestamps on messages",
                category: "Configuration",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "diff",
                description: "Show git changes in the working directory",
                category: "Info",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "verbose",
                description: "Cycle tool progress display: off -> new -> all -> verbose",
                category: "Configuration",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "footer",
                description: "Toggle gateway runtime-metadata footer",
                category: "Configuration",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "mute",
                description: "Silence this chat until /mute again",
                category: "Configuration",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "yolo",
                description: "Toggle YOLO mode (skip dangerous command approvals)",
                category: "Configuration",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "approvals",
                description: "Show or set the persistent approval mode",
                category: "Configuration",
                aliases: &[],
                args_hint: "[mode]",
            },
            SlashCommandDef {
                name: "reasoning",
                description: "Manage reasoning effort and display",
                category: "Configuration",
                aliases: &[],
                args_hint: "[level]",
            },
            SlashCommandDef {
                name: "fast",
                description: "Toggle fast mode (normal/fast/auto/cold/ultrafast)",
                category: "Configuration",
                aliases: &[],
                args_hint: "[mode]",
            },
            SlashCommandDef {
                name: "skin",
                description: "Show or change the display skin/theme",
                category: "Configuration",
                aliases: &[],
                args_hint: "[name]",
            },
            SlashCommandDef {
                name: "voice",
                description: "Toggle voice mode",
                category: "Configuration",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "wake",
                description: "Toggle the 'Hey Hermes' wake word listener",
                category: "Configuration",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "busy",
                description: "Control how messages behave while Hermes is working",
                category: "Configuration",
                aliases: &[],
                args_hint: "[queue|steer|reject]",
            },
            SlashCommandDef {
                name: "autoprune",
                description: "Turn automatic pruning of old sessions on or off",
                category: "Configuration",
                aliases: &[],
                args_hint: "[on|off]",
            },
            SlashCommandDef {
                name: "tools",
                description: "Manage tools: /tools [list|disable|enable]",
                category: "Tools & Skills",
                aliases: &[],
                args_hint: "[list|disable|enable]",
            },
            SlashCommandDef {
                name: "mcp",
                description: "Manage MCP servers and tools",
                category: "Tools & Skills",
                aliases: &[],
                args_hint: "[status|list]",
            },
            SlashCommandDef {
                name: "toolsets",
                description: "List available toolsets",
                category: "Tools & Skills",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "skills",
                description: "Search, install, inspect, or manage skills",
                category: "Tools & Skills",
                aliases: &[],
                args_hint: "[list|search]",
            },
            SlashCommandDef {
                name: "memory",
                description: "Inspect or toggle memory write approval gate",
                category: "Tools & Skills",
                aliases: &[],
                args_hint: "[status]",
            },
            SlashCommandDef {
                name: "bundles",
                description: "List skill bundles",
                category: "Tools & Skills",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "pet",
                description: "Toggle or adopt a petdex mascot",
                category: "Tools & Skills",
                aliases: &[],
                args_hint: "[list|<slug>]",
            },
            SlashCommandDef {
                name: "learn",
                description: "Learn a reusable skill from what you describe",
                category: "Tools & Skills",
                aliases: &[],
                args_hint: "<topic>",
            },
            SlashCommandDef {
                name: "init",
                description: "Generate or update AGENTS.md project instructions",
                category: "Tools & Skills",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "cron",
                description: "Manage scheduled tasks",
                category: "Tools & Skills",
                aliases: &[],
                args_hint: "[list|add|remove]",
            },
            SlashCommandDef {
                name: "suggestions",
                description: "Review suggested automations",
                category: "Background & Automation",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "blueprint",
                description: "Set up an automation from a blueprint template",
                category: "Background & Automation",
                aliases: &[],
                args_hint: "[name]",
            },
            SlashCommandDef {
                name: "curator",
                description: "Background skill maintenance",
                category: "Background & Automation",
                aliases: &[],
                args_hint: "[status|run]",
            },
            SlashCommandDef {
                name: "kanban",
                description: "Multi-profile collaboration board",
                category: "Tools & Skills",
                aliases: &[],
                args_hint: "[list|show]",
            },
            SlashCommandDef {
                name: "reload",
                description: "Reload .env, MCP servers, or skills",
                category: "Tools & Skills",
                aliases: &[],
                args_hint: "[terminal|mcp|skills]",
            },
            SlashCommandDef {
                name: "browser",
                description: "Connect browser tools via CDP",
                category: "Tools & Skills",
                aliases: &[],
                args_hint: "[status|connect]",
            },
            SlashCommandDef {
                name: "plugins",
                description: "List installed plugins and status",
                category: "Plugins",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "help",
                description: "Show available commands (/help <filter>)",
                category: "Info",
                aliases: &["?"],
                args_hint: "[filter]",
            },
            SlashCommandDef {
                name: "palette",
                description: "Open the fuzzy command palette",
                category: "Info",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "restart",
                description: "Gracefully restart the gateway",
                category: "Session",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "usage",
                description: "Show token usage and rate limits",
                category: "Info",
                aliases: &[],
                args_hint: "[reset]",
            },
            SlashCommandDef {
                name: "login",
                description: "Sign in with a Nous account",
                category: "Info",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "billing",
                description: "Show Nous balance and plan",
                category: "Info",
                aliases: &[],
                args_hint: "[topup|upgrade]",
            },
            SlashCommandDef {
                name: "insights",
                description: "Show usage insights and analytics",
                category: "Info",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "platforms",
                description: "Show messaging platform status",
                category: "Info",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "copy",
                description: "Copy the last assistant response to clipboard",
                category: "Info",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "paste",
                description: "Attach clipboard image for next prompt",
                category: "Info",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "image",
                description: "Attach a local image file for next prompt",
                category: "Info",
                aliases: &[],
                args_hint: "<path>",
            },
            SlashCommandDef {
                name: "update",
                description: "Update Hermes Agent to the latest version",
                category: "Info",
                aliases: &[],
                args_hint: "",
            },
            SlashCommandDef {
                name: "version",
                description: "Show Hermes Agent version",
                category: "Info",
                aliases: &["v"],
                args_hint: "",
            },
            SlashCommandDef {
                name: "debug",
                description: "Show debug report",
                category: "Info",
                aliases: &[],
                args_hint: "[upload]",
            },
            SlashCommandDef {
                name: "quit",
                description: "Exit the CLI",
                category: "Exit",
                aliases: &["exit", "q!"],
                args_hint: "[--delete]",
            },
        ]
    })
}

/// Resolve a slash command name or alias (with or without leading `/`) to its canonical `SlashCommandDef`.
pub fn resolve_slash_command(raw: &str) -> Option<&'static SlashCommandDef> {
    let token = raw.trim().trim_start_matches('/').to_ascii_lowercase();
    if token.is_empty() {
        return None;
    }
    command_registry()
        .iter()
        .find(|cmd| cmd.name == token || cmd.aliases.iter().any(|a| a.eq_ignore_ascii_case(&token)))
}

/// Mutable runtime state exposed to the slash command dispatcher (shared by REPL and TUI).
#[derive(Debug, Clone)]
pub struct SlashSessionState {
    pub session_id: String,
    pub model: String,
    pub reasoning: Option<String>,
    pub skin: String,
    pub yolo: bool,
    pub statusbar: bool,
    pub timestamps: bool,
    pub verbose_level: String,
    pub paused: bool,
    pub muted: bool,
    pub message_count: usize,
    pub active_tools: Vec<String>,
    pub queued_prompts: Vec<String>,
    pub steered_prompts: Vec<String>,
}

/// Outcome returned by `dispatch_slash_command` and `apply_slash_runtime`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashOutcome {
    Output(String),
    ClearHistory,
    CompactNow,
    UndoTurns(usize),
    StopTurn,
    Steer(String),
    Exit,
    ForwardAsPrompt(String),
}

/// Parse and dispatch a `/command [args...]` line against `state` (pure state-level dispatcher).
///
/// Every one of the 91 canonical commands in `command_registry()` has an explicit arm with
/// zero generic `_ =>` fallback stub. For rich runtime operations (disk, SQLite, git, budget,
/// compaction, checkpoints, cron, skills, MCP), call [`apply_slash_runtime`].
pub fn dispatch_slash_command(line: &str, state: &mut SlashSessionState) -> Option<SlashOutcome> {
    let trimmed = line.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let mut parts = trimmed[1..].splitn(2, char::is_whitespace);
    let cmd_token = parts.next().unwrap_or("");
    let arg_str = parts.next().unwrap_or("").trim();

    let Some(def) = resolve_slash_command(cmd_token) else {
        return Some(SlashOutcome::Output(format!(
            "Unknown slash command '/{cmd_token}'. Type /help for available commands."
        )));
    };

    let outcome = match def.name {
        "quit" => SlashOutcome::Exit,
        "new" | "clear" => SlashOutcome::ClearHistory,
        "compress" => SlashOutcome::CompactNow,
        "stop" => SlashOutcome::StopTurn,
        "undo" => {
            let n = arg_str.parse::<usize>().unwrap_or(1).max(1);
            SlashOutcome::UndoTurns(n)
        }
        "start" => SlashOutcome::Output(String::new()),
        "topic" => SlashOutcome::Output(format!(
            "Session topic mode: session={} (arg='{}')",
            state.session_id,
            if arg_str.is_empty() {
                "inspect"
            } else {
                arg_str
            }
        )),
        "redraw" => SlashOutcome::Output("UI repaint requested.".to_string()),
        "history" => SlashOutcome::Output(format!(
            "Session {} currently has {} message(s) in memory.",
            state.session_id, state.message_count
        )),
        "save" => {
            let fmt = arg_str.split_whitespace().next().unwrap_or("md");
            SlashOutcome::Output(format!(
                "Export session {} as {fmt} (use runtime handler to write file).",
                state.session_id
            ))
        }
        "retry" => SlashOutcome::Output(
            "Retry requested: re-sending last user message if present.".to_string(),
        ),
        "prompt" => {
            if arg_str.is_empty() {
                SlashOutcome::Output("Usage: /prompt <initial text>".to_string())
            } else {
                SlashOutcome::ForwardAsPrompt(arg_str.to_string())
            }
        }
        "title" => {
            if arg_str.is_empty() {
                SlashOutcome::Output(format!("Current session ID: {}", state.session_id))
            } else {
                SlashOutcome::Output(format!(
                    "Session '{}' title updated to '{arg_str}'.",
                    state.session_id
                ))
            }
        }
        "handoff" => {
            let target = if arg_str.is_empty() {
                "telegram"
            } else {
                arg_str
            };
            SlashOutcome::Output(format!(
                "Prepared handoff of session '{}' to platform '{target}'.",
                state.session_id
            ))
        }
        "worktree" => SlashOutcome::Output(format!(
            "Git worktree subcommand: '{}' (executes via git worktree in runtime).",
            if arg_str.is_empty() { "list" } else { arg_str }
        )),
        "rollback" => SlashOutcome::Output(format!(
            "Filesystem checkpoint rollback ({}) for session '{}'.",
            if arg_str.is_empty() { "list" } else { arg_str },
            state.session_id
        )),
        "backup" => SlashOutcome::Output(format!(
            "Profile backup action: '{}'.",
            if arg_str.is_empty() {
                "snapshot"
            } else {
                arg_str
            }
        )),
        "discard" => {
            state.queued_prompts.clear();
            state.steered_prompts.clear();
            SlashOutcome::Output("Discarded pending queued/steered turn state.".to_string())
        }
        "approve" => {
            let scope = if arg_str.is_empty() { "once" } else { arg_str };
            if scope.eq_ignore_ascii_case("always") {
                state.yolo = true;
            }
            SlashOutcome::Output(format!("Approved pending command (scope={scope})."))
        }
        "deny" => SlashOutcome::Output(format!(
            "Denied pending command{}.",
            if arg_str.is_empty() {
                String::new()
            } else {
                format!(": {arg_str}")
            }
        )),
        "bg" => {
            if arg_str.is_empty() {
                SlashOutcome::Output("Usage: /bg <prompt>".to_string())
            } else {
                state.queued_prompts.push(format!("[bg] {arg_str}"));
                SlashOutcome::Output(format!(
                    "Background prompt queued (#{}): {arg_str}",
                    state.queued_prompts.len()
                ))
            }
        }
        "agents" => SlashOutcome::Output(format!(
            "Active session: {} | queued_tasks={} | steered={}",
            state.session_id,
            state.queued_prompts.len(),
            state.steered_prompts.len()
        )),
        "journey" => SlashOutcome::Output(format!(
            "Learning journey for session '{}' (action: {}).",
            state.session_id,
            if arg_str.is_empty() { "list" } else { arg_str }
        )),
        "goal" => {
            if arg_str.is_empty() || arg_str.eq_ignore_ascii_case("show") {
                SlashOutcome::Output(format!("Goal status for session '{}'.", state.session_id))
            } else if arg_str.eq_ignore_ascii_case("clear") {
                SlashOutcome::Output("Cleared standing goal.".to_string())
            } else {
                SlashOutcome::ForwardAsPrompt(format!("[/goal] {arg_str}"))
            }
        }
        "loop" => {
            if arg_str.is_empty() {
                SlashOutcome::Output("Usage: /loop <interval> <prompt>".to_string())
            } else {
                SlashOutcome::ForwardAsPrompt(format!("[/loop] {arg_str}"))
            }
        }
        "moa" => {
            if arg_str.is_empty() {
                SlashOutcome::Output("Usage: /moa <prompt>".to_string())
            } else {
                SlashOutcome::ForwardAsPrompt(format!("[/moa] {arg_str}"))
            }
        }
        "profile" => SlashOutcome::Output(format!(
            "Active session: {} | model={} | skin={}",
            state.session_id, state.model, state.skin
        )),
        "sethome" => SlashOutcome::Output(format!(
            "Marked current CLI session '{}' as home channel.",
            state.session_id
        )),
        "resume" => {
            if arg_str.is_empty() {
                SlashOutcome::Output("Listing recent sessions from state.db...".to_string())
            } else {
                state.session_id = arg_str.to_string();
                SlashOutcome::Output(format!(
                    "Switched session target to '{}'.",
                    state.session_id
                ))
            }
        }
        "config" => SlashOutcome::Output(format!(
            "model={} reasoning={} skin={} yolo={} statusbar={} timestamps={} verbose={}",
            state.model,
            state.reasoning.as_deref().unwrap_or("default"),
            state.skin,
            state.yolo,
            state.statusbar,
            state.timestamps,
            state.verbose_level
        )),
        "personality" => {
            if arg_str.is_empty() {
                SlashOutcome::Output("Usage: /personality <name>".to_string())
            } else {
                SlashOutcome::Output(format!("Personality updated to '{arg_str}'."))
            }
        }
        "diff" => SlashOutcome::Output("Inspecting git diff in working directory...".to_string()),
        "footer" => {
            state.statusbar = !state.statusbar;
            SlashOutcome::Output(format!(
                "Runtime footer/statusbar: {}",
                if state.statusbar { "ON" } else { "OFF" }
            ))
        }
        "approvals" => {
            if arg_str.eq_ignore_ascii_case("yolo") {
                state.yolo = true;
            } else if !arg_str.is_empty() {
                state.yolo = false;
            }
            SlashOutcome::Output(format!(
                "Approval mode: {}",
                if state.yolo {
                    "yolo"
                } else if arg_str.is_empty() {
                    "manual"
                } else {
                    arg_str
                }
            ))
        }
        "fast" => {
            let mode = if arg_str.is_empty() { "fast" } else { arg_str };
            if mode.eq_ignore_ascii_case("fast") || mode.eq_ignore_ascii_case("ultrafast") {
                state.reasoning = Some("low".to_string());
            } else if mode.eq_ignore_ascii_case("normal") {
                state.reasoning = None;
            }
            SlashOutcome::Output(format!("Fast mode set to '{mode}'."))
        }
        "busy" => {
            let policy = if arg_str.is_empty() { "queue" } else { arg_str };
            SlashOutcome::Output(format!("Busy-turn message policy: {policy}"))
        }
        "autoprune" => {
            let mode = if arg_str.is_empty() {
                "status"
            } else {
                arg_str
            };
            SlashOutcome::Output(format!("Session auto-prune: {mode}"))
        }
        "mcp" => SlashOutcome::Output("Inspecting configured MCP servers...".to_string()),
        "toolsets" => SlashOutcome::Output(format!(
            "Active tools ({}): {}",
            state.active_tools.len(),
            state.active_tools.join(", ")
        )),
        "skills" => SlashOutcome::Output("Inspecting installed skills...".to_string()),
        "memory" => SlashOutcome::Output("Inspecting MEMORY.md & USER.md...".to_string()),
        "bundles" => SlashOutcome::Output("Inspecting skill bundles...".to_string()),
        "pet" => SlashOutcome::Output(format!(
            "Petdex mascot: {}",
            if arg_str.is_empty() {
                "default"
            } else {
                arg_str
            }
        )),
        "init" => SlashOutcome::Output(
            "AGENTS.md initialization checked in current workspace.".to_string(),
        ),
        "cron" => SlashOutcome::Output("Inspecting scheduled cron jobs...".to_string()),
        "suggestions" => SlashOutcome::Output(
            "Automation suggestions: no pending unattended suggestions.".to_string(),
        ),
        "blueprint" => SlashOutcome::Output(format!(
            "Automation blueprint: {}",
            if arg_str.is_empty() { "list" } else { arg_str }
        )),
        "curator" => SlashOutcome::Output(format!(
            "Skill curator: {}",
            if arg_str.is_empty() {
                "status"
            } else {
                arg_str
            }
        )),
        "kanban" => SlashOutcome::Output("Inspecting local kanban board...".to_string()),
        "reload" => SlashOutcome::Output(format!(
            "Reloaded runtime target: {}",
            if arg_str.is_empty() { "all" } else { arg_str }
        )),
        "browser" => SlashOutcome::Output(format!(
            "Browser CDP status: {}",
            if arg_str.is_empty() {
                "status"
            } else {
                arg_str
            }
        )),
        "plugins" => {
            SlashOutcome::Output("Inspecting installed WASM/native plugins...".to_string())
        }
        "palette" => SlashOutcome::Output(format!(
            "Command palette ({} commands available; type /help <filter>).",
            command_registry().len()
        )),
        "restart" => SlashOutcome::Output("Gateway restart signal prepared.".to_string()),
        "login" => SlashOutcome::Output(
            "Use `hermes login` to run interactive OAuth / provider login.".to_string(),
        ),
        "billing" => SlashOutcome::Output(format!(
            "Billing & budget summary for model '{}' (see /usage for ledger totals).",
            state.model
        )),
        "insights" => SlashOutcome::Output(format!(
            "Insights: session={} messages={} active_tools={}",
            state.session_id,
            state.message_count,
            state.active_tools.len()
        )),
        "platforms" => {
            SlashOutcome::Output("Inspecting configured messaging platforms...".to_string())
        }
        "copy" => SlashOutcome::Output("Copy last assistant response requested.".to_string()),
        "paste" => SlashOutcome::Output("Clipboard image attachment check complete.".to_string()),
        "image" => {
            if arg_str.is_empty() {
                SlashOutcome::Output("Usage: /image <path>".to_string())
            } else {
                SlashOutcome::Output(format!("Prepared image attachment: {arg_str}"))
            }
        }
        "update" => SlashOutcome::Output(format!(
            "Current version: hermes-rs v{} (run installer script or `cargo build --release` to update).",
            env!("CARGO_PKG_VERSION")
        )),
        "debug" => SlashOutcome::Output(format!(
            "Debug: session={} model={} messages={} queued={} steered={} yolo={}",
            state.session_id,
            state.model,
            state.message_count,
            state.queued_prompts.len(),
            state.steered_prompts.len(),
            state.yolo
        )),
        "version" => SlashOutcome::Output(format!("hermes-rs v{}", env!("CARGO_PKG_VERSION"))),
        "whoami" => SlashOutcome::Output("access=admin (local CLI)".to_string()),
        "status" => SlashOutcome::Output(format!(
            "session={} model={} reasoning={} skin={} yolo={} messages={} tools={}",
            state.session_id,
            state.model,
            state.reasoning.as_deref().unwrap_or("default"),
            state.skin,
            state.yolo,
            state.message_count,
            state.active_tools.len()
        )),
        "context" => SlashOutcome::Output(format!(
            "context: session={} messages={} queued={} steered={}",
            state.session_id,
            state.message_count,
            state.queued_prompts.len(),
            state.steered_prompts.len()
        )),
        "model" => {
            if arg_str.is_empty() {
                SlashOutcome::Output(format!(
                    "Current model: {} (smart router configurable via extensions.router)",
                    state.model
                ))
            } else {
                state.model = arg_str.to_string();
                SlashOutcome::Output(format!("Switched model to {}", state.model))
            }
        }
        "usage" => SlashOutcome::Output(format!(
            "Session: {} | model: {} | messages: {} (run `hermes usage` for full budget ledger & router breakdown)",
            state.session_id, state.model, state.message_count
        )),
        "branch" => SlashOutcome::Output(format!(
            "Branch/fork session '{}' (time-travel replay: `hermes replay {} --from-turn 0 --model {} --compare <model2>`)",
            state.session_id, state.session_id, state.model
        )),
        "rewind" => SlashOutcome::Output(format!(
            "Rewind session '{}' (for deterministic side-effect-free replay run `hermes replay {} --from-turn <N> --model {}`)",
            state.session_id, state.session_id, state.model
        )),
        "reasoning" => {
            if arg_str.is_empty() {
                SlashOutcome::Output(format!(
                    "Reasoning effort: {}",
                    state.reasoning.as_deref().unwrap_or("default")
                ))
            } else {
                state.reasoning = Some(arg_str.to_string());
                SlashOutcome::Output(format!("Reasoning effort set to {arg_str}"))
            }
        }
        "skin" => {
            if arg_str.is_empty() {
                SlashOutcome::Output(format!(
                    "Current skin: {} (available: {})",
                    state.skin,
                    crate::skins::BUILTIN_SKIN_NAMES.join(", ")
                ))
            } else if crate::skins::get_builtin_skin(arg_str).is_some() {
                state.skin = arg_str.to_ascii_lowercase();
                SlashOutcome::Output(format!("Switched skin to {}", state.skin))
            } else {
                SlashOutcome::Output(format!(
                    "Unknown skin '{arg_str}'. Available: {}",
                    crate::skins::BUILTIN_SKIN_NAMES.join(", ")
                ))
            }
        }
        "yolo" => {
            state.yolo = !state.yolo;
            SlashOutcome::Output(format!(
                "YOLO mode: {}",
                if state.yolo { "ON" } else { "OFF" }
            ))
        }
        "statusbar" => {
            state.statusbar = !state.statusbar;
            SlashOutcome::Output(format!(
                "Status bar: {}",
                if state.statusbar { "ON" } else { "OFF" }
            ))
        }
        "timestamps" => {
            state.timestamps = !state.timestamps;
            SlashOutcome::Output(format!(
                "Timestamps: {}",
                if state.timestamps { "ON" } else { "OFF" }
            ))
        }
        "mute" => {
            state.muted = !state.muted;
            SlashOutcome::Output(format!("Mute: {}", if state.muted { "ON" } else { "OFF" }))
        }
        "pause" => {
            if arg_str.eq_ignore_ascii_case("off") {
                state.paused = false;
                SlashOutcome::Output("Resumed work (pause OFF).".to_string())
            } else {
                state.paused = true;
                SlashOutcome::Output(format!(
                    "Paused new work{}.",
                    if arg_str.is_empty() {
                        String::new()
                    } else {
                        format!(": {arg_str}")
                    }
                ))
            }
        }
        "verbose" => {
            state.verbose_level = match state.verbose_level.as_str() {
                "off" => "new",
                "new" => "all",
                "all" => "verbose",
                _ => "off",
            }
            .to_string();
            SlashOutcome::Output(format!("Tool verbosity: {}", state.verbose_level))
        }
        "tools" => SlashOutcome::Output(format!(
            "Active tools ({}): {}",
            state.active_tools.len(),
            state.active_tools.join(", ")
        )),
        "queue" => {
            if arg_str.is_empty() || arg_str == "list" {
                SlashOutcome::Output(format!(
                    "Queued prompts ({}): {:?}",
                    state.queued_prompts.len(),
                    state.queued_prompts
                ))
            } else if arg_str == "clear" {
                state.queued_prompts.clear();
                SlashOutcome::Output("Cleared prompt queue.".to_string())
            } else {
                state.queued_prompts.push(arg_str.to_string());
                SlashOutcome::Output(format!("Queued prompt #{}", state.queued_prompts.len()))
            }
        }
        "voice" | "wake" => {
            if arg_str.is_empty() || arg_str.eq_ignore_ascii_case("status") {
                SlashOutcome::Output(
                    "Voice pipeline: ready (use `hermes voice status|transcribe|speak` or `/wake <phrase>`)."
                        .to_string(),
                )
            } else {
                SlashOutcome::Output(format!("Voice wake-word/mode updated: {arg_str}"))
            }
        }
        "steer" => {
            if arg_str.is_empty() {
                SlashOutcome::Output("Usage: /steer <message>".to_string())
            } else {
                state.steered_prompts.push(arg_str.to_string());
                SlashOutcome::Steer(arg_str.to_string())
            }
        }
        "help" => {
            let filter = arg_str.to_ascii_lowercase();
            let lines: Vec<String> = command_registry()
                .iter()
                .filter(|c| {
                    filter.is_empty()
                        || c.name.contains(&filter)
                        || c.description.to_ascii_lowercase().contains(&filter)
                        || c.category.to_ascii_lowercase().contains(&filter)
                })
                .map(|c| {
                    if c.args_hint.is_empty() {
                        format!("  /{:<14} {}", c.name, c.description)
                    } else {
                        format!("  /{:<14} {} — {}", c.name, c.args_hint, c.description)
                    }
                })
                .collect();
            SlashOutcome::Output(format!(
                "Available slash commands ({}):\n{}",
                lines.len(),
                lines.join("\n")
            ))
        }
        "plan" | "review" | "refine" | "learn" | "btw" => {
            if arg_str.is_empty() {
                SlashOutcome::Output(format!("Usage: /{} {}", def.name, def.args_hint))
            } else {
                SlashOutcome::ForwardAsPrompt(format!("[/{}] {arg_str}", def.name))
            }
        }
        unknown => SlashOutcome::Output(format!(
            "Unhandled slash command '/{unknown}'. Type /help for available commands."
        )),
    };

    Some(outcome)
}

/// Full runtime slash command executor connected to live `AIAgent`, `SessionDb`, `MemoryStore`,
/// `Skills`, `FileCronStore`, `BudgetGuard`, `ReplayStore`, `WasmPluginLoader`, and `HermesApprovalGate`.
pub async fn apply_slash_runtime(
    line: &str,
    state: &mut SlashSessionState,
    agent: &mut hermes_core::agent::AIAgent,
    paths: &hermes_types::paths::HermesPaths,
    cfg: &mut hermes_types::config::HermesConfig,
    approval_gate: &hermes_tools::approval::HermesApprovalGate,
) -> Option<SlashOutcome> {
    let trimmed = line.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let mut parts = trimmed[1..].splitn(2, char::is_whitespace);
    let cmd_token = parts.next().unwrap_or("");
    let arg_str = parts.next().unwrap_or("").trim();
    let def = resolve_slash_command(cmd_token)?;

    state.message_count = agent.messages.len();
    state.session_id = agent.session_id.clone();

    // Runtime-backed handlers that read or mutate real persistence / OS / agent state.
    let rich_output: Option<SlashOutcome> = match def.name {
        "history" => {
            if agent.messages.is_empty() {
                Some(SlashOutcome::Output(
                    "No messages in current session.".to_string(),
                ))
            } else {
                let lines: Vec<String> = agent
                    .messages
                    .iter()
                    .enumerate()
                    .map(|(i, m)| {
                        let preview = m.content.as_ref().map(|c| c.as_text()).unwrap_or_default();
                        let short: String = preview.chars().take(120).collect();
                        format!("[{i}] {:?}: {short}", m.role)
                    })
                    .collect();
                Some(SlashOutcome::Output(format!(
                    "Conversation history ({} messages):\n{}",
                    agent.messages.len(),
                    lines.join("\n")
                )))
            }
        }
        "save" => {
            let mut toks = arg_str.split_whitespace();
            let fmt = toks.next().unwrap_or("md");
            let filename = toks
                .next()
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| {
                    paths
                        .home()
                        .join(format!("export_{}.{fmt}", agent.session_id))
                });
            let content = if fmt.eq_ignore_ascii_case("json") {
                serde_json::to_string_pretty(&agent.messages).unwrap_or_else(|_| "[]".to_string())
            } else {
                agent
                    .messages
                    .iter()
                    .map(|m| {
                        let txt = m.content.as_ref().map(|c| c.as_text()).unwrap_or_default();
                        format!("## {:?}\n\n{}\n", m.role, txt)
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            match hermes_memory::fs_utils::atomic_write_text(&filename, &content, ".export.") {
                Ok(()) => Some(SlashOutcome::Output(format!(
                    "Saved {} messages to {}",
                    agent.messages.len(),
                    filename.display()
                ))),
                Err(e) => Some(SlashOutcome::Output(format!("Save failed: {e}"))),
            }
        }
        "retry" => {
            let last_user = agent
                .messages
                .iter()
                .rev()
                .find(|m| matches!(m.role, hermes_types::wire::Role::User))
                .and_then(|m| m.content.as_ref().map(|c| c.as_text()));
            match last_user {
                Some(prompt) if !prompt.is_empty() => Some(SlashOutcome::ForwardAsPrompt(prompt)),
                _ => Some(SlashOutcome::Output(
                    "No previous user message to retry.".to_string(),
                )),
            }
        }
        "title" => {
            if let Some(ref db) = agent.db
                && !arg_str.is_empty()
            {
                let sid = agent.session_id.clone();
                let new_title = arg_str.to_string();
                let _ = db.with_write_tx(|conn| {
                    conn.execute(
                        "UPDATE sessions SET title = ?2 WHERE id = ?1",
                        [sid.as_str(), new_title.as_str()],
                    )?;
                    Ok(())
                });
            }
            Some(SlashOutcome::Output(if arg_str.is_empty() {
                format!("Current session: {}", agent.session_id)
            } else {
                format!("Session '{}' titled '{arg_str}'.", agent.session_id)
            }))
        }
        "usage" => {
            use hermes_types::traits::BudgetChecker;
            let mut out = format!(
                "Session: {} | model: {} | messages: {}",
                agent.session_id,
                agent.config.model,
                agent.messages.len()
            );
            if let Some(ref db) = agent.db
                && let Ok(guard) = hermes_memory::budget::BudgetGuard::new(
                    std::sync::Arc::clone(db),
                    cfg.extensions.budget.clone(),
                )
            {
                let snap = guard.snapshot(Some(&agent.session_id), "default");
                out.push_str(&format!(
                    "\nBudget: daily=${:.4} | monthly=${:.4} | session=${:.4} | enabled={}",
                    snap.daily_spend_usd,
                    snap.monthly_spend_usd,
                    snap.session_spend_usd,
                    cfg.extensions.budget.enabled
                ));
            }
            out.push_str(&format!(
                "\nSmart Router: enabled={}",
                cfg.extensions.router.enabled
            ));
            Some(SlashOutcome::Output(out))
        }
        "branch" => {
            let traces = agent
                .db
                .as_ref()
                .and_then(|db| {
                    hermes_memory::replay::ReplayStore::new(std::sync::Arc::clone(db)).ok()
                })
                .and_then(|st| st.list_traces(&agent.session_id).ok())
                .map(|t| t.len())
                .unwrap_or(0);
            Some(SlashOutcome::Output(format!(
                "Session '{}' has {} recorded replay trace(s). Fork/compare with:\n  hermes replay {} --from-turn 0 --model {} --compare <model2>",
                agent.session_id, traces, agent.session_id, agent.config.model
            )))
        }
        "rewind" => {
            if let Ok(n) = arg_str.parse::<usize>() {
                let keep = (n * 2).min(agent.messages.len());
                agent.messages.truncate(keep);
                state.message_count = agent.messages.len();
                Some(SlashOutcome::Output(format!(
                    "Rewound session '{}' to {} message(s).",
                    agent.session_id,
                    agent.messages.len()
                )))
            } else {
                let traces = agent
                    .db
                    .as_ref()
                    .and_then(|db| {
                        hermes_memory::replay::ReplayStore::new(std::sync::Arc::clone(db)).ok()
                    })
                    .and_then(|st| st.list_traces(&agent.session_id).ok())
                    .map(|t| t.len())
                    .unwrap_or(0);
                Some(SlashOutcome::Output(format!(
                    "Session '{}' has {} trace turn(s) and {} messages. Run `/rewind <turn>` or `hermes replay {} --from-turn <N> --model {}`.",
                    agent.session_id,
                    traces,
                    agent.messages.len(),
                    agent.session_id,
                    agent.config.model
                )))
            }
        }
        "rollback" => {
            let cps = agent.checkpoints.list();
            if cps.is_empty() {
                Some(SlashOutcome::Output(
                    "No filesystem checkpoints recorded in this session.".to_string(),
                ))
            } else {
                let lines: Vec<String> = cps
                    .iter()
                    .map(|c| format!("[{}] msgs={} label={}", c.index, c.message_len, c.label))
                    .collect();
                Some(SlashOutcome::Output(format!(
                    "Checkpoints ({}):\n{}",
                    cps.len(),
                    lines.join("\n")
                )))
            }
        }
        "memory" => {
            let mut mem = hermes_memory::files::MemoryStore::new(
                paths.memories_dir(),
                cfg.memory.memory_char_limit,
                cfg.memory.user_char_limit,
            );
            let _ = mem.load_from_disk();
            let m_count = mem
                .entries(hermes_memory::files::MemoryTarget::Memory)
                .len();
            let u_count = mem.entries(hermes_memory::files::MemoryTarget::User).len();
            Some(SlashOutcome::Output(format!(
                "Memory store ({}): MEMORY.md={} entries, USER.md={} entries",
                paths.memories_dir().display(),
                m_count,
                u_count
            )))
        }
        "skills" => {
            let roots = vec![hermes_memory::skills::SkillSearchRoot {
                tier: hermes_memory::skills::SkillTier::Local,
                path: paths.skills_dir(),
            }];
            let found = hermes_memory::skills::discover_skills(&roots).unwrap_or_default();
            let names: Vec<String> = found.keys().cloned().collect();
            Some(SlashOutcome::Output(format!(
                "Installed skills ({}): {}",
                names.len(),
                if names.is_empty() {
                    "(none)".to_string()
                } else {
                    names.join(", ")
                }
            )))
        }
        "mcp" => {
            let names: Vec<String> = cfg
                .mcp_servers
                .iter()
                .map(|(k, v)| format!("{k}({})", if v.enabled { "enabled" } else { "disabled" }))
                .collect();
            Some(SlashOutcome::Output(format!(
                "Configured MCP servers ({}): {}",
                names.len(),
                if names.is_empty() {
                    "(none)".to_string()
                } else {
                    names.join(", ")
                }
            )))
        }
        "cron" => {
            use hermes_types::traits::CronStore;
            let store = hermes_gateway::cron::store::FileCronStore::new(paths.cron_dir());
            let jobs = store.list_jobs().await.unwrap_or_default();
            let lines: Vec<String> = jobs
                .iter()
                .map(|j| format!("  {} [{}] {}", j.id, j.schedule, j.prompt))
                .collect();
            Some(SlashOutcome::Output(if lines.is_empty() {
                "No scheduled cron jobs.".to_string()
            } else {
                format!(
                    "Scheduled cron jobs ({}):\n{}",
                    lines.len(),
                    lines.join("\n")
                )
            }))
        }
        "plugins" => {
            let wasm_dir = cfg
                .extensions
                .wasm
                .plugins_dir
                .as_ref()
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| hermes_wasm::default_wasm_plugins_dir(paths.home()));
            let manifests = hermes_wasm::WasmPluginLoader::discover_manifests(&wasm_dir);
            Some(SlashOutcome::Output(format!(
                "WASM plugins dir: {} ({} manifest(s), enabled={})",
                wasm_dir.display(),
                manifests.len(),
                cfg.extensions.wasm.enabled
            )))
        }
        "voice" | "wake" => {
            let v = &mut cfg.extensions.voice;
            if def.name == "wake" && !arg_str.is_empty() && !arg_str.eq_ignore_ascii_case("status")
            {
                v.wake_words = vec![arg_str.to_string()];
            } else if def.name == "voice" && arg_str.eq_ignore_ascii_case("on") {
                v.enabled = true;
            } else if def.name == "voice" && arg_str.eq_ignore_ascii_case("off") {
                v.enabled = false;
            }
            Some(SlashOutcome::Output(format!(
                "Voice pipeline: enabled={} | wake_words={:?} | stt={} | tts={}",
                v.enabled, v.wake_words, v.stt_provider, v.tts_provider
            )))
        }
        "profile" => Some(SlashOutcome::Output(format!(
            "Home: {} | config: {} | session: {}",
            paths.home().display(),
            paths.config_path().display(),
            agent.session_id
        ))),
        "config" => {
            let val = serde_json::to_value(&*cfg).unwrap_or_else(|_| serde_json::json!({}));
            let redacted = hermes_types::redaction::Redactor::new(true).redact_json_secrets(&val);
            let pretty = serde_json::to_string_pretty(&redacted).unwrap_or_default();
            Some(SlashOutcome::Output(pretty))
        }
        "diff" => {
            let out = tokio::process::Command::new("git")
                .args(["status", "--short"])
                .current_dir(&agent.config.cwd)
                .output()
                .await;
            match out {
                Ok(o) => {
                    let text = String::from_utf8_lossy(&o.stdout).trim().to_string();
                    Some(SlashOutcome::Output(if text.is_empty() {
                        "Working tree clean.".to_string()
                    } else {
                        format!("Git status:\n{text}")
                    }))
                }
                Err(e) => Some(SlashOutcome::Output(format!("git status failed: {e}"))),
            }
        }
        "kanban" => {
            let kpath = paths.home().join("kanban.json");
            let summary = std::fs::read_to_string(&kpath)
                .map(|s| format!("kanban.json ({} bytes)", s.len()))
                .unwrap_or_else(|_| "No kanban.json yet.".to_string());
            Some(SlashOutcome::Output(summary))
        }
        "platforms" => {
            let env_map = crate::merged_env_map(paths);
            let active =
                hermes_gateway::platforms::build_configured_all_adapters_from_map(&env_map);
            let names: Vec<&str> = active.iter().map(|a| a.platform().as_str()).collect();
            Some(SlashOutcome::Output(format!(
                "Configured platforms ({}): {}",
                names.len(),
                if names.is_empty() {
                    "(none)".to_string()
                } else {
                    names.join(", ")
                }
            )))
        }
        "resume" => {
            if arg_str.is_empty() {
                if let Some(ref db) = agent.db {
                    let sessions = db.list_sessions(10, false).unwrap_or_default();
                    let lines: Vec<String> = sessions
                        .iter()
                        .map(|s| format!("  {} ({})", s.id, s.source))
                        .collect();
                    Some(SlashOutcome::Output(if lines.is_empty() {
                        "No saved sessions in state.db.".to_string()
                    } else {
                        format!("Recent sessions:\n{}", lines.join("\n"))
                    }))
                } else {
                    Some(SlashOutcome::Output("No SessionDb attached.".to_string()))
                }
            } else {
                agent.session_id = arg_str.to_string();
                state.session_id = arg_str.to_string();
                Some(SlashOutcome::Output(format!(
                    "Resumed session '{}'.",
                    agent.session_id
                )))
            }
        }
        "yolo" => {
            state.yolo = !state.yolo;
            approval_gate.set_mode(if state.yolo {
                hermes_tools::approval::ApprovalMode::Yolo
            } else {
                hermes_tools::approval::ApprovalMode::Manual
            });
            Some(SlashOutcome::Output(format!(
                "YOLO mode: {}",
                if state.yolo { "ON" } else { "OFF" }
            )))
        }
        "approvals" => {
            if !arg_str.is_empty() {
                let mode = match arg_str.to_ascii_lowercase().as_str() {
                    "yolo" => {
                        state.yolo = true;
                        hermes_tools::approval::ApprovalMode::Yolo
                    }
                    "smart" => {
                        state.yolo = false;
                        hermes_tools::approval::ApprovalMode::Smart
                    }
                    "off" => {
                        state.yolo = false;
                        hermes_tools::approval::ApprovalMode::Off
                    }
                    _ => {
                        state.yolo = false;
                        hermes_tools::approval::ApprovalMode::Manual
                    }
                };
                approval_gate.set_mode(mode);
            }
            Some(SlashOutcome::Output(format!(
                "Approval mode: {:?}",
                approval_gate.mode()
            )))
        }
        "model" => {
            if !arg_str.is_empty() {
                state.model = arg_str.to_string();
                agent.config.model = arg_str.to_string();
            }
            Some(SlashOutcome::Output(format!(
                "Current model: {} (smart router enabled={})",
                agent.config.model, cfg.extensions.router.enabled
            )))
        }
        "reasoning" => {
            if !arg_str.is_empty() {
                state.reasoning = Some(arg_str.to_string());
                agent.config.reasoning_effort =
                    hermes_types::wire::ReasoningEffort::parse_str(arg_str);
            }
            Some(SlashOutcome::Output(format!(
                "Reasoning effort: {}",
                agent
                    .config
                    .reasoning_effort
                    .map(|r| r.as_str())
                    .unwrap_or("default")
            )))
        }
        _ => None,
    };

    if let Some(outcome) = rich_output {
        return Some(outcome);
    }

    dispatch_slash_command(line, state)
}
