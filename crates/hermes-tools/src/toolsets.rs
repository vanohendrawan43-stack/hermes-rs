//! Static toolset definitions, `_HERMES_CORE_TOOLS` (41), platform bundles,
//! and legacy tool aliases mirrored 1:1 from `tools/toolsets.py` &
//! `session_rules/tool_call_entries.py`.

use std::collections::{BTreeMap, HashSet};

/// Legacy tool-name aliases accepted at every dispatch seam.
pub const LEGACY_TOOL_ALIASES: &[(&str, &str)] = &[
    ("todo", "todo_list"),
    ("cronjob", "cronjob_manage"),
    ("process", "process_manage"),
    ("tour", "gui_tour"),
    ("tip", "show_tip"),
];

/// Resolve a legacy tool alias to its canonical tool name.
pub fn resolve_legacy_alias(name: &str) -> &str {
    for &(alias, canonical) in LEGACY_TOOL_ALIASES {
        if alias == name {
            return canonical;
        }
    }
    name
}

/// Core 41 tools shared across CLI and messaging platform bundles (`_HERMES_CORE_TOOLS`).
pub const HERMES_CORE_TOOLS: &[&str] = &[
    "web_search",
    "web_extract",
    "terminal",
    "process_manage",
    "read_file",
    "write_file",
    "patch",
    "search_files",
    "vision_analyze",
    "image_generate",
    "skills_list",
    "skill_view",
    "skill_manage",
    "browser_exec",
    "browser_cdp",
    "browser_dialog",
    "browser_vault",
    "text_to_speech",
    "todo_list",
    "memory",
    "session_search",
    "clarify",
    "execute_code",
    "delegate_task",
    "cronjob_manage",
    "kanban_show",
    "kanban_list",
    "kanban_complete",
    "kanban_block",
    "kanban_request_review",
    "kanban_request_changes",
    "kanban_heartbeat",
    "kanban_comment",
    "kanban_create",
    "kanban_link",
    "kanban_unblock",
    "kanban_attach",
    "kanban_attach_url",
    "kanban_attachments",
    "computer_use",
    "manage_connections",
];

/// Untrusted webhook-safe tools (no file or shell execution).
pub const HERMES_WEBHOOK_SAFE_TOOLS: &[&str] =
    &["web_search", "web_extract", "vision_analyze", "clarify"];

/// Desktop client-surface toolsets added by the GUI client, never by config.
pub const CLIENT_SURFACE_TOOLSETS: &[&str] = &["project", "desktop_ui", "catalog"];

/// Resolve enabled toolset names into a deduplicated set of allowed tool names.
pub fn select_tool_names(
    enabled_toolsets: &[String],
    disabled_toolsets: &[String],
    dynamic_toolsets: &BTreeMap<String, Vec<String>>,
) -> HashSet<String> {
    let mut allowed = HashSet::new();
    for ts in enabled_toolsets {
        for t in expand_toolset(ts, dynamic_toolsets) {
            allowed.insert(t);
        }
    }
    for ts in disabled_toolsets {
        for t in expand_toolset(ts, dynamic_toolsets) {
            allowed.remove(&t);
        }
    }
    allowed
}

/// Expand a single static or dynamic toolset name into its member tool names.
pub fn expand_toolset(name: &str, dynamic_toolsets: &BTreeMap<String, Vec<String>>) -> Vec<String> {
    if let Some(custom) = dynamic_toolsets.get(name) {
        return custom.clone();
    }
    let slice: &[&str] = match name {
        "web" => &["web_search", "web_extract"],
        "search" => &["web_search"],
        "terminal" => &["terminal", "process_manage"],
        "file" => &["read_file", "write_file", "patch", "search_files"],
        "vision" => &["vision_analyze"],
        "video" => &["video_analyze"],
        "image_gen" => &["image_generate"],
        "video_gen" => &["video_generate", "xai_video_edit", "xai_video_extend"],
        "tts" => &["text_to_speech"],
        "browser" | "browser-use" => &[
            "browser_exec",
            "browser_cdp",
            "browser_dialog",
            "browser_vault",
        ],
        "computer_use" => &["computer_use"],
        "skills" => &["skills_list", "skill_view", "skill_manage"],
        "todo" => &["todo_list"],
        "memory" => &["memory"],
        "session_search" => &["session_search"],
        "clarify" => &["clarify"],
        "code_execution" => &["execute_code"],
        "delegation" => &["delegate_task"],
        "cronjob" => &["cronjob_manage"],
        "connections" => &["manage_connections"],
        "catalog" => &["manage_catalog"],
        "discord" => &["discord"],
        "discord_admin" => &["discord_admin"],
        "project" => &["desktop_project"],
        "onboarding" => &["setup_beat"],
        "safe" => &[
            "read_file",
            "search_files",
            "web_search",
            "web_extract",
            "skills_list",
            "skill_view",
            "session_search",
        ],
        "coding" => &[
            "terminal",
            "process_manage",
            "read_file",
            "write_file",
            "patch",
            "search_files",
            "web_search",
            "web_extract",
            "skills_list",
            "skill_view",
            "skill_manage",
            "todo_list",
            "memory",
            "session_search",
            "clarify",
            "execute_code",
            "delegate_task",
        ],
        "hermes-webhook" => HERMES_WEBHOOK_SAFE_TOOLS,
        "hermes-cli" | "hermes-acp" | "hermes-api-server" | "hermes-cron" | "hermes-telegram"
        | "hermes-discord" | "hermes-whatsapp" | "hermes-slack" | "hermes-signal"
        | "hermes-bluebubbles" | "hermes-email" | "hermes-mattermost" | "hermes-matrix"
        | "hermes-sms" | "hermes-gateway" => HERMES_CORE_TOOLS,
        // Allow specifying an individual tool name directly
        single => return vec![resolve_legacy_alias(single).to_owned()],
    };
    slice.iter().map(|s| (*s).to_owned()).collect()
}
