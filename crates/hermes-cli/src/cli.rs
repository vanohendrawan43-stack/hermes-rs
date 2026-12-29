//! Full `clap` command tree for `hermes`:
//! - All global flags (`-p`, `-z`, `-m`, `--provider`, `--base-url`, `--reasoning`,
//!   `-t`, `-s`, `-r`, `-c`, `--yolo`, `--tui`, `--cli`)
//! - All 71 canonical subcommands (+ aliases: `proxy`, `resume`, `learning`, `memory-graph`,
//!   `connector-transfer`, `serve`, `gui`) matching `./reference/hermes-agent/hermes_cli/subcommands/_registry.py`.

use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "hermes",
    version,
    about = "Hermes AI Agent (Rust 1:1 port of NousResearch/hermes-agent)"
)]
pub struct Cli {
    /// Profile name (`~/.hermes/profiles/<name>`)
    #[arg(short = 'p', long = "profile", global = true)]
    pub profile: Option<String>,

    /// One-shot mode: run a single prompt and print only the final response
    #[arg(short = 'z', long = "oneshot", global = true)]
    pub oneshot: Option<String>,

    /// Model identifier override
    #[arg(short = 'm', long = "model", global = true)]
    pub model: Option<String>,

    /// Provider name override (e.g. openrouter, openai, anthropic, bedrock, ollama)
    #[arg(long = "provider", global = true)]
    pub provider: Option<String>,

    /// Base URL override for the LLM provider
    #[arg(long = "base-url", global = true)]
    pub base_url: Option<String>,

    /// Reasoning effort (`none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`, `ultra`)
    #[arg(long = "reasoning", global = true)]
    pub reasoning: Option<String>,

    /// Enabled toolsets (comma-separated or repeated)
    #[arg(short = 't', long = "toolsets", global = true, value_delimiter = ',')]
    pub toolsets: Vec<String>,

    /// Preload specific skills (comma-separated or repeated)
    #[arg(short = 's', long = "skills", global = true, value_delimiter = ',')]
    pub skills: Vec<String>,

    /// Resume a specific session ID (or `latest`)
    #[arg(short = 'r', long = "resume", global = true)]
    pub resume: Option<String>,

    /// Continue the most recent session (optional title/filter)
    #[arg(short = 'c', long = "continue", global = true, num_args = 0..=1, default_missing_value = "latest")]
    pub continue_session: Option<String>,

    /// Auto-approve all non-hardline commands and writes
    #[arg(long = "yolo", global = true)]
    pub yolo: bool,

    /// Launch interactive TUI mode
    #[arg(long = "tui", global = true)]
    pub tui: bool,

    /// Force classic line-based CLI REPL mode
    #[arg(long = "cli", global = true)]
    pub cli_mode: bool,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

/// Complete set of 71 canonical Hermes subcommands (+ aliases).
#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Interactive chat REPL or single-shot query (`-q`)
    Chat {
        #[arg(short = 'q', long = "query")]
        query: Option<String>,
    },
    /// Inspect or select default LLM model
    Model {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Mixture-of-Agents presets and execution
    Moa {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Manage fallback provider chain
    Fallback {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Manage isolated git worktrees
    Worktree {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Browser CDP connection and vault management
    Browser {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Secret store inspection and management
    Secrets {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Network egress policy management
    Egress {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Migrate configuration or state schemas
    Migrate {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Codex runtime status and configuration
    #[command(name = "codex-runtime")]
    CodexRuntime {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Messaging gateway daemon and control
    #[command(visible_alias = "proxy")]
    Gateway {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Language Server Protocol integration
    Lsp {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// First-run interactive setup wizard
    Setup {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// WhatsApp bridge pairing and status
    Whatsapp {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// WhatsApp Cloud API configuration
    #[command(name = "whatsapp-cloud")]
    WhatsappCloud {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Slack adapter setup and diagnostics
    Slack {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Send a one-off message through a configured platform
    Send {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Interactive OAuth / provider login
    Login {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Clear stored provider authentication
    Logout {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Manage pooled provider credentials and OAuth tokens
    Auth {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Show Hermes runtime, provider, memory, and session status
    Status {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Pause or resume Hermes work globally
    #[command(visible_alias = "resume")]
    Pause {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Manage scheduled cron jobs (`jobs.json`)
    Cron {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Manage inbound webhook routes
    Webhook {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Peer-to-peer relay and pairing
    Peer {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Nous Portal account, balance, and models
    Portal {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Manage local kanban board tasks
    Kanban {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Manage Desktop Projects
    Project {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Manage shell hooks
    Hooks {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Run health and environment diagnostics
    Doctor {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Run verification checks against workspace
    Verify {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Security posture and redaction audit
    Security {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Inspect or configure dangerous-command approval policies
    Approvals {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Dump diagnostic state snapshot
    Dump {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Generate redacted debug report
    Debug {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Create, list, or restore profile backups
    Backup {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// List or restore filesystem turn checkpoints
    Checkpoints {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Import external conversation transcripts
    Import {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Cloud sandbox backend configuration
    Cloud {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// View or modify `config.yaml`
    Config {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// List or switch display skins/themes
    Skin {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Open safe command console
    Console {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Manage DM pairing codes and allowlists
    Pairing {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// List, inspect, or manage installed skills
    Skills {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// List or manage skill bundles
    Bundles {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Manage bound user devices/machines
    Machines {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// List or manage installed plugins
    Plugins {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Run or inspect background skill curator
    Curator {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Petdex mascot selection
    Pets {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Clipboard helper utilities
    Clipboard {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Learning journey & memory graph timeline
    #[command(visible_aliases = ["learning", "memory-graph"])]
    Journey {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Inspect or edit curated `MEMORY.md` / `USER.md`
    Memory {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Inspect available tools and toolsets
    Tools {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Computer-use driver configuration
    #[command(name = "computer-use")]
    ComputerUse {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Manage MCP servers (`list`, `status`, `test`)
    Mcp {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Manage remote connectors
    #[command(visible_alias = "connector-transfer")]
    Connectors {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// List, search, inspect, or delete past sessions in `state.db`
    Sessions {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Usage analytics and insights from `state.db`
    Insights {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Token usage summary from `state.db`
    Usage {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Runtime monitoring status
    Monitoring {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Manage encrypted browser vault
    Vault {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Check for updates
    Update {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Uninstall Hermes installation
    Uninstall {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Start `hermes-acp` stdio JSON-RPC IDE adapter (full server in Fase 7B)
    Acp {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Manage named Hermes profiles (`list`, `current`, `create`, `use`)
    Profile {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Generate shell completion scripts (`bash`, `zsh`, `fish`, `powershell`)
    Completion {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Web UI dashboard server
    #[command(visible_alias = "serve")]
    Dashboard {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Webapp companion configuration
    Webapp {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Launch desktop GUI surface
    #[command(visible_alias = "gui")]
    Desktop {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// View Hermes log files (`agent.log`, `errors.log`, `gateway.log`)
    Logs {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Measure system prompt + tool schema token budget
    #[command(name = "prompt-size")]
    PromptSize {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Time-travel session replay & parallel model A/B evaluation (Fase 12)
    Replay {
        /// Source session ID recorded in `ext_replay_traces`
        session_id: String,
        /// Turn index to fork and replay from
        #[arg(long = "from-turn", default_value_t = 0)]
        from_turn: usize,
        /// Primary model to evaluate
        #[arg(long)]
        model: Option<String>,
        /// Additional model(s) for parallel A/B comparison
        #[arg(long)]
        compare: Vec<String>,
        /// Execute live tools instead of deterministic stubbed historical tool outputs
        #[arg(long = "live-tools", default_value_t = false)]
        live_tools: bool,
        /// Emit machine-readable JSON output
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Cross-OS background service manager (`install|uninstall|start|stop|status|render`, Fase 15)
    Service {
        /// Action: install, uninstall, start, stop, status, or render
        action: String,
        /// Target platform override: windows, sc, systemd, or launchd
        #[arg(long)]
        platform: Option<String>,
        /// Preview commands and write descriptor without invoking OS service tools
        #[arg(long = "dry-run", default_value_t = false)]
        dry_run: bool,
        /// Optional output directory for generated descriptor files
        #[arg(long = "output-dir")]
        output_dir: Option<std::path::PathBuf>,
    },
    /// Smart Model Router configuration (`status|enable|disable|set-tier`)
    Router {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Offline Voice Pipeline (`status|transcribe|speak`, Fase 16)
    Voice {
        /// Action: status, transcribe, or speak
        action: String,
        /// Input WAV path (for transcribe) or text prompt (for speak)
        #[arg(long)]
        input: Option<String>,
        /// Output audio path (for speak)
        #[arg(long)]
        output: Option<std::path::PathBuf>,
        /// Optional STT/TTS HTTP base URL override
        #[arg(long = "base-url")]
        base_url: Option<String>,
    },
}

/// Canonical names of all 71 subcommands (for parity verification tests).
pub const ALL_CANONICAL_SUBCOMMANDS: &[&str] = &[
    "chat",
    "model",
    "moa",
    "fallback",
    "worktree",
    "browser",
    "secrets",
    "egress",
    "migrate",
    "codex-runtime",
    "gateway",
    "lsp",
    "setup",
    "whatsapp",
    "whatsapp-cloud",
    "slack",
    "send",
    "login",
    "logout",
    "auth",
    "status",
    "pause",
    "cron",
    "webhook",
    "peer",
    "portal",
    "kanban",
    "project",
    "hooks",
    "doctor",
    "verify",
    "security",
    "approvals",
    "dump",
    "debug",
    "backup",
    "checkpoints",
    "import",
    "cloud",
    "config",
    "skin",
    "console",
    "pairing",
    "skills",
    "bundles",
    "machines",
    "plugins",
    "curator",
    "pets",
    "clipboard",
    "journey",
    "memory",
    "tools",
    "computer-use",
    "mcp",
    "connectors",
    "sessions",
    "insights",
    "usage",
    "monitoring",
    "vault",
    "update",
    "uninstall",
    "acp",
    "profile",
    "completion",
    "dashboard",
    "webapp",
    "desktop",
    "logs",
    "prompt-size",
];
