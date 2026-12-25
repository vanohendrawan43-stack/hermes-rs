//! Shared constants mirrored 1:1 from `reference/hermes-agent/hermes_constants.py`.

use std::sync::LazyLock;

use regex::Regex;

/// Current `config.yaml` schema version (matches `cli-config.yaml.example`).
pub const CONFIG_VERSION: u32 = 61;

/// TUI busy-indicator styles.
pub const INDICATOR_STYLES: &[&str] = &["ascii", "emoji", "kaomoji", "unicode"];
pub const DEFAULT_INDICATOR_STYLE: &str = "kaomoji";

/// Maximum attachment size for browser-hosted uploads (16 MiB).
pub const WEBAPP_ATTACHMENT_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Emergency disk reserve filename at the Hermes root.
pub const DISK_RESERVE_NAME: &str = ".disk_reserve";

/// Hermes-managed runtime download directories excluded from backups & profile clones.
pub const LOCAL_RUNTIME_ROOT_DIRS: &[&str] = &["models", "runtimes", "node", ".disk_reserve"];

/// Connector downloads subdirectory under `HERMES_HOME`.
pub const CONNECTOR_DOWNLOADS_SUBDIR: &str = "downloads/connectors";

/// Scratch directory lifecycle defaults.
pub const SCRATCH_DIR_MARKER_ENV: &str = "HERMES_SCRATCH_DIR";
pub const SCRATCH_MAX_IDLE_HOURS: u64 = 24;
pub const SOCKET_TMPDIR_MAX_LEN: usize = 50;

/// Exit code emitted by the gateway on fatal configuration errors (EX_CONFIG).
pub const GATEWAY_FATAL_CONFIG_EXIT_CODE: i32 = 78;

/// Stream / finish-reason sentinels.
pub const PARTIAL_STREAM_STUB_ID: &str = "partial-stream-stub";
pub const FINISH_REASON_LENGTH: &str = "length";

/// OpenRouter defaults and routing-variant suffixes.
pub const OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
pub const OPENROUTER_MODELS_URL: &str = "https://openrouter.ai/api/v1/models";
pub const OPENROUTER_VARIANT_SUFFIXES: &[&str] = &["nitro", "floor", "exacto", "online"];

/// Vercel AI Gateway default base URL.
pub const AI_GATEWAY_BASE_URL: &str = "https://ai-gateway.vercel.sh/v1";

/// Valid reasoning effort strings (matches `VALID_REASONING_EFFORTS`).
pub const VALID_REASONING_EFFORTS: &[&str] = &[
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "ultra",
    "persistent",
];

/// Regex validating named profile identifiers (`^[a-z0-9][a-z0-9_-]{0,63}$`).
pub static PROFILE_ID_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"^[a-z0-9][a-z0-9_-]{0,63}$").expect("valid static PROFILE_ID_RE")
});

/// Returns `true` if `name` is a valid named profile identifier.
pub fn is_valid_profile_id(name: &str) -> bool {
    PROFILE_ID_RE.is_match(name)
}

/// Returns the base model ID when `model_id` carries a recognized OpenRouter
/// routing-variant suffix (`:nitro`, `:floor`, `:exacto`, `:online`), or `None`.
///
/// Mirrors `hermes_constants.py::openrouter_variant_base`.
pub fn openrouter_variant_base(model_id: &str) -> Option<&str> {
    let (base, suffix) = model_id.rsplit_once(':')?;
    if base.is_empty() {
        return None;
    }
    let lower = suffix.to_ascii_lowercase();
    if OPENROUTER_VARIANT_SUFFIXES.contains(&lower.as_str()) {
        Some(base)
    } else {
        None
    }
}
