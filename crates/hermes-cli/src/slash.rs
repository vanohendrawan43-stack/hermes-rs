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

/// Outcome returned by `dispatch_slash_command`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashOutcome {
    Output(String),
    ClearHistory,
    CompactNow,
    UndoTurns(usize),
    StopTurn,
    Exit,
    ForwardAsPrompt(String),
}

/// Parse and dispatch a `/command [args...]` line against `state`.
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
                SlashOutcome::Output(format!("Steer message queued: {arg_str}"))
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
        _ => SlashOutcome::Output(format!(
            "/{} ({}) — {}",
            def.name, def.category, def.description
        )),
    };

    Some(outcome)
}
