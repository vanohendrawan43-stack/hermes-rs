//! `config.yaml` (`_config_version: 61`) and `.env` configuration loader,
//! mirrored 1:1 from `reference/hermes-agent/cli-config.yaml.example`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::constants::{CONFIG_VERSION, DEFAULT_INDICATOR_STYLE, OPENROUTER_BASE_URL};
use crate::paths::HermesPaths;
use crate::wire::ApiMode;
use crate::{HermesError, Result};

/// Complete Hermes configuration (`~/.hermes/config.yaml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HermesConfig {
    #[serde(rename = "_config_version", default = "default_config_version")]
    pub config_version: u32,

    #[serde(default)]
    pub database: DatabaseConfig,

    #[serde(default)]
    pub runtime: RuntimeConfig,

    #[serde(default)]
    pub attachments: AttachmentsConfig,

    #[serde(default)]
    pub plugins: PluginsConfig,

    #[serde(default)]
    pub model: ModelConfig,

    #[serde(default)]
    pub providers: BTreeMap<String, CustomProviderConfig>,

    #[serde(default)]
    pub timeouts: TimeoutsConfig,

    #[serde(default)]
    pub provider_routing: Option<ProviderRoutingConfig>,

    #[serde(default)]
    pub openrouter: OpenRouterConfig,

    #[serde(default)]
    pub terminal: TerminalConfig,

    #[serde(default)]
    pub compression: CompressionConfig,

    #[serde(default)]
    pub memory: MemoryConfig,

    #[serde(default)]
    pub skills: SkillsConfig,

    #[serde(default)]
    pub delegation: DelegationConfig,

    #[serde(default)]
    pub display: DisplayConfig,

    #[serde(default)]
    pub security: SecurityConfig,

    #[serde(default)]
    pub approvals: ApprovalsConfig,

    #[serde(default)]
    pub mcp_servers: BTreeMap<String, McpServerConfig>,

    #[serde(default)]
    pub cron: CronConfig,

    #[serde(default)]
    pub gateway: GatewayConfig,

    /// Optional v2 extensions configuration (default disabled; omitted when default for v1.0.6 parity).
    #[serde(default, skip_serializing_if = "ExtensionsConfig::is_default")]
    pub extensions: ExtensionsConfig,

    /// Preserve unknown / plugin-specific top-level sections losslessly.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

fn default_config_version() -> u32 {
    CONFIG_VERSION
}

impl Default for HermesConfig {
    fn default() -> Self {
        Self {
            config_version: CONFIG_VERSION,
            database: DatabaseConfig::default(),
            runtime: RuntimeConfig::default(),
            attachments: AttachmentsConfig::default(),
            plugins: PluginsConfig::default(),
            model: ModelConfig::default(),
            providers: BTreeMap::new(),
            timeouts: TimeoutsConfig::default(),
            provider_routing: None,
            openrouter: OpenRouterConfig::default(),
            terminal: TerminalConfig::default(),
            compression: CompressionConfig::default(),
            memory: MemoryConfig::default(),
            skills: SkillsConfig::default(),
            delegation: DelegationConfig::default(),
            display: DisplayConfig::default(),
            security: SecurityConfig::default(),
            approvals: ApprovalsConfig::default(),
            mcp_servers: BTreeMap::new(),
            cron: CronConfig::default(),
            gateway: GatewayConfig::default(),
            extensions: ExtensionsConfig::default(),
            extra: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabaseConfig {
    #[serde(default = "default_journal_mode")]
    pub journal_mode: String,
    #[serde(default)]
    pub wal_autocheckpoint: Option<i64>,
    #[serde(default)]
    pub journal_size_limit: Option<i64>,
    #[serde(default)]
    pub synchronous: Option<String>,
    #[serde(default)]
    pub cache_size: Option<i64>,
    #[serde(default)]
    pub mmap_size: Option<i64>,
    #[serde(default)]
    pub temp_store: Option<String>,
}

fn default_journal_mode() -> String {
    "wal".to_string()
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            journal_mode: default_journal_mode(),
            wal_autocheckpoint: None,
            journal_size_limit: None,
            synchronous: None,
            cache_size: None,
            mmap_size: None,
            temp_store: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeConfig {
    #[serde(default = "default_nofile_soft_limit")]
    pub nofile_soft_limit: Option<u64>,
    #[serde(default = "default_malloc_arena_max")]
    pub malloc_arena_max: Option<u64>,
    #[serde(default = "default_disk_reserve_mb")]
    pub disk_reserve_mb: Option<u64>,
}

fn default_nofile_soft_limit() -> Option<u64> {
    Some(4096)
}
fn default_malloc_arena_max() -> Option<u64> {
    Some(4)
}
fn default_disk_reserve_mb() -> Option<u64> {
    Some(16)
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            nofile_soft_limit: default_nofile_soft_limit(),
            malloc_arena_max: default_malloc_arena_max(),
            disk_reserve_mb: default_disk_reserve_mb(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentsConfig {
    #[serde(default = "default_attachments_storage")]
    pub storage: String,
}

fn default_attachments_storage() -> String {
    "hermes-home".to_string()
}

impl Default for AttachmentsConfig {
    fn default() -> Self {
        Self {
            storage: default_attachments_storage(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginsConfig {
    #[serde(default = "default_clone_timeout")]
    pub clone_timeout_seconds: u64,
    #[serde(default)]
    pub auto_apply: Option<bool>,
    #[serde(default)]
    pub system_prompt_sections_max_chars: Option<usize>,
}

fn default_clone_timeout() -> u64 {
    300
}

impl Default for PluginsConfig {
    fn default() -> Self {
        Self {
            clone_timeout_seconds: default_clone_timeout(),
            auto_apply: None,
            system_prompt_sections_max_chars: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelConfig {
    #[serde(default = "default_model_name", alias = "model")]
    pub default: String,
    #[serde(default = "default_provider_name")]
    pub provider: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default = "default_base_url")]
    pub base_url: String,
    #[serde(default = "default_true")]
    pub streaming: bool,
    #[serde(default)]
    pub context_length: Option<u64>,
    #[serde(default)]
    pub ollama_num_ctx: Option<u64>,
    #[serde(default)]
    pub default_headers: BTreeMap<String, String>,
    #[serde(default)]
    pub extra_headers: BTreeMap<String, String>,
    #[serde(default)]
    pub auth_mode: Option<String>,
}

fn default_model_name() -> String {
    "anthropic/claude-opus-4.6".to_string()
}
fn default_provider_name() -> String {
    "auto".to_string()
}
fn default_base_url() -> String {
    OPENROUTER_BASE_URL.to_string()
}
fn default_true() -> bool {
    true
}

impl ModelConfig {
    /// Return an explicitly configured `base_url` only when it is non-empty AND is not the
    /// default OpenRouter URL left behind when the user switched `model.provider` to another provider.
    pub fn explicit_base_url(&self) -> Option<&str> {
        let trimmed = self.base_url.trim();
        if trimmed.is_empty() {
            return None;
        }
        let prov = self.provider.trim().to_ascii_lowercase();
        let is_default_openrouter = trimmed.eq_ignore_ascii_case(OPENROUTER_BASE_URL);
        if is_default_openrouter && !prov.is_empty() && prov != "auto" && prov != "openrouter" {
            return None;
        }
        Some(trimmed)
    }
}

impl Default for ModelConfig {
    fn default() -> Self {
        Self {
            default: default_model_name(),
            provider: default_provider_name(),
            api_key: None,
            base_url: default_base_url(),
            streaming: true,
            context_length: None,
            ollama_num_ctx: None,
            default_headers: BTreeMap::new(),
            extra_headers: BTreeMap::new(),
            auth_mode: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CustomProviderConfig {
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub key_env: Option<String>,
    #[serde(default)]
    pub key_cmd: Option<String>,
    #[serde(default)]
    pub api_mode: Option<ApiMode>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub extra_headers: BTreeMap<String, String>,
    #[serde(default)]
    pub extra_body: BTreeMap<String, Value>,
    #[serde(default)]
    pub session_affinity_header: Option<String>,
    #[serde(default)]
    pub request_timeout_seconds: Option<u64>,
    #[serde(default)]
    pub stale_timeout_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct TimeoutsConfig {
    #[serde(default)]
    pub tools: ToolTimeoutsConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolTimeoutsConfig {
    #[serde(default = "default_tool_timeout")]
    pub concurrent_batch: u64,
    #[serde(default = "default_tool_timeout")]
    pub sequential_call: u64,
}

fn default_tool_timeout() -> u64 {
    420
}

impl Default for ToolTimeoutsConfig {
    fn default() -> Self {
        Self {
            concurrent_batch: default_tool_timeout(),
            sequential_call: default_tool_timeout(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ProviderRoutingConfig {
    #[serde(default)]
    pub sort: Option<String>,
    #[serde(default)]
    pub only: Option<Vec<String>>,
    #[serde(default)]
    pub ignore: Option<Vec<String>>,
    #[serde(default)]
    pub order: Option<Vec<String>>,
    #[serde(default)]
    pub require_parameters: Option<bool>,
    #[serde(default)]
    pub data_collection: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenRouterConfig {
    #[serde(default = "default_true")]
    pub response_cache: bool,
    #[serde(default = "default_or_cache_ttl")]
    pub response_cache_ttl: u64,
}

fn default_or_cache_ttl() -> u64 {
    300
}

impl Default for OpenRouterConfig {
    fn default() -> Self {
        Self {
            response_cache: true,
            response_cache_ttl: default_or_cache_ttl(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalConfig {
    #[serde(default = "default_terminal_backend")]
    pub backend: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default = "default_terminal_timeout")]
    pub timeout: u64,
    #[serde(default)]
    pub docker_image: Option<String>,
    #[serde(default)]
    pub modal_image: Option<String>,
}

fn default_terminal_backend() -> String {
    "local".to_string()
}
fn default_terminal_timeout() -> u64 {
    180
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            backend: default_terminal_backend(),
            cwd: None,
            timeout: default_terminal_timeout(),
            docker_image: None,
            modal_image: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompressionConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_compression_threshold")]
    pub threshold_percent: f64,
    #[serde(default = "default_protect_first_n")]
    pub protect_first_n: usize,
    #[serde(default = "default_protect_last_n")]
    pub protect_last_n: usize,
    #[serde(default = "default_summary_target_ratio")]
    pub summary_target_ratio: f64,
    #[serde(default)]
    pub micro_compact_enabled: bool,
    #[serde(default)]
    pub proactive_prune_tokens: usize,
}

fn default_compression_threshold() -> f64 {
    0.50
}
fn default_protect_first_n() -> usize {
    3
}
fn default_protect_last_n() -> usize {
    20
}
fn default_summary_target_ratio() -> f64 {
    0.20
}

impl Default for CompressionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold_percent: default_compression_threshold(),
            protect_first_n: default_protect_first_n(),
            protect_last_n: default_protect_last_n(),
            summary_target_ratio: default_summary_target_ratio(),
            micro_compact_enabled: false,
            proactive_prune_tokens: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryConfig {
    #[serde(default = "default_true")]
    pub memory_enabled: bool,
    #[serde(default = "default_true")]
    pub user_profile_enabled: bool,
    #[serde(default = "default_memory_char_limit")]
    pub memory_char_limit: usize,
    #[serde(default = "default_user_char_limit")]
    pub user_char_limit: usize,
    #[serde(default = "default_nudge_interval")]
    pub nudge_interval: usize,
    #[serde(default)]
    pub provider: Option<String>,
}

fn default_memory_char_limit() -> usize {
    2200
}
fn default_user_char_limit() -> usize {
    1375
}
fn default_nudge_interval() -> usize {
    10
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            memory_enabled: true,
            user_profile_enabled: true,
            memory_char_limit: default_memory_char_limit(),
            user_char_limit: default_user_char_limit(),
            nudge_interval: default_nudge_interval(),
            provider: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillsConfig {
    #[serde(default = "default_skill_nudge_interval")]
    pub creation_nudge_interval: usize,
    #[serde(default = "default_skill_index_desc_limit")]
    pub index_desc_limit: usize,
    #[serde(default)]
    pub create_dir: Option<String>,
    #[serde(default)]
    pub external_dirs: Vec<String>,
    #[serde(default)]
    pub guard_agent_created: bool,
}

fn default_skill_nudge_interval() -> usize {
    10
}
fn default_skill_index_desc_limit() -> usize {
    60
}

impl Default for SkillsConfig {
    fn default() -> Self {
        Self {
            creation_nudge_interval: default_skill_nudge_interval(),
            index_desc_limit: default_skill_index_desc_limit(),
            create_dir: None,
            external_dirs: Vec::new(),
            guard_agent_created: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelegationConfig {
    #[serde(default = "default_max_spawn_depth")]
    pub max_spawn_depth: usize,
    #[serde(default = "default_max_concurrent_children")]
    pub max_concurrent_children: usize,
    #[serde(default)]
    pub child_timeout_seconds: Option<u64>,
    #[serde(default)]
    pub subagent_auto_approve: bool,
    #[serde(default = "default_oneshot_max_children")]
    pub oneshot_max_children: usize,
}

fn default_max_spawn_depth() -> usize {
    1
}
fn default_max_concurrent_children() -> usize {
    10
}
fn default_oneshot_max_children() -> usize {
    2
}

impl Default for DelegationConfig {
    fn default() -> Self {
        Self {
            max_spawn_depth: default_max_spawn_depth(),
            max_concurrent_children: default_max_concurrent_children(),
            child_timeout_seconds: None,
            subagent_auto_approve: false,
            oneshot_max_children: default_oneshot_max_children(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayConfig {
    #[serde(default = "default_skin")]
    pub skin: String,
    #[serde(default = "default_indicator")]
    pub indicator_style: String,
    #[serde(default = "default_true")]
    pub streaming: bool,
    #[serde(default)]
    pub interface: Option<String>,
}

fn default_skin() -> String {
    "default".to_string()
}
fn default_indicator() -> String {
    DEFAULT_INDICATOR_STYLE.to_string()
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            skin: default_skin(),
            indicator_style: default_indicator(),
            streaming: true,
            interface: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityConfig {
    #[serde(default = "default_true")]
    pub redact_secrets: bool,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            redact_secrets: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ApprovalsConfig {
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub tools: BTreeMap<String, String>,
    #[serde(default)]
    pub command_allowlist: Vec<String>,
    #[serde(default)]
    pub command_denylist: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpServerConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub transport: Option<String>,
    #[serde(default = "default_mcp_timeout")]
    pub timeout: u64,
    #[serde(default = "default_mcp_connect_timeout")]
    pub connect_timeout: u64,
    #[serde(default)]
    pub supports_parallel_tool_calls: bool,
    #[serde(default)]
    pub trust: Option<String>,
    #[serde(default)]
    pub bearer_token: Option<String>,
    #[serde(default)]
    pub proxy: Option<String>,
    #[serde(default)]
    pub client_cert: Option<String>,
    #[serde(default)]
    pub client_key: Option<String>,
    #[serde(default)]
    pub ca_cert: Option<String>,
    #[serde(default)]
    pub include_tools: Vec<String>,
    #[serde(default)]
    pub exclude_tools: Vec<String>,
    #[serde(default)]
    pub deferred: bool,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: None,
            url: None,
            headers: BTreeMap::new(),
            transport: None,
            timeout: default_mcp_timeout(),
            connect_timeout: default_mcp_connect_timeout(),
            supports_parallel_tool_calls: false,
            trust: None,
            bearer_token: None,
            proxy: None,
            client_cert: None,
            client_key: None,
            ca_cert: None,
            include_tools: Vec::new(),
            exclude_tools: Vec::new(),
            deferred: false,
        }
    }
}

fn default_mcp_timeout() -> u64 {
    300
}
fn default_mcp_connect_timeout() -> u64 {
    60
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CronConfig {
    #[serde(default = "default_max_parallel_jobs")]
    pub max_parallel_jobs: usize,
    #[serde(default = "default_inactivity_timeout")]
    pub inactivity_timeout_seconds: u64,
}

fn default_max_parallel_jobs() -> usize {
    4
}
fn default_inactivity_timeout() -> u64 {
    600
}

impl Default for CronConfig {
    fn default() -> Self {
        Self {
            max_parallel_jobs: default_max_parallel_jobs(),
            inactivity_timeout_seconds: default_inactivity_timeout(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct GatewayConfig {
    #[serde(default)]
    pub group_sessions_per_user: bool,
    #[serde(default)]
    pub thread_sessions_per_user: bool,
    #[serde(default)]
    pub max_concurrent_sessions: Option<usize>,
}

impl HermesConfig {
    /// Load `config.yaml` from the given path, or return `Default` if the file does not exist.
    /// Automatically strips a leading UTF-8 BOM (`\u{FEFF}`) written by Windows Notepad / PowerShell 5.1.
    pub fn load_from_path(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw_full = fs::read_to_string(path)?;
        let raw = raw_full.strip_prefix('\u{FEFF}').unwrap_or(&raw_full);
        if raw.trim().is_empty() {
            return Ok(Self::default());
        }
        let cfg: Self = serde_yml::from_str(raw)?;
        Ok(cfg)
    }

    /// Load `config.yaml` from `HermesPaths`.
    pub fn load(paths: &HermesPaths) -> Result<Self> {
        Self::load_from_path(&paths.config_path())
    }

    /// Atomically persist `config.yaml` to the given path.
    pub fn save_to_path(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let yaml = serde_yml::to_string(self)?;
        let tmp = path.with_extension("yaml.tmp");
        fs::write(&tmp, yaml)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }
}

/// Optional v2 extensions configuration (`extensions:` section in `config.yaml`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExtensionsConfig {
    #[serde(default)]
    pub budget: BudgetConfig,
    #[serde(default)]
    pub router: RouterConfig,
    #[serde(default)]
    pub semantic: SemanticMemoryConfig,
    #[serde(default)]
    pub wasm: WasmSandboxConfig,
    #[serde(default)]
    pub os: OsSandboxConfig,
    #[serde(default)]
    pub voice: VoicePipelineConfig,
}

impl ExtensionsConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Offline Voice Pipeline configuration (`extensions.voice`, Fase 16).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoicePipelineConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_wake_words")]
    pub wake_words: Vec<String>,
    #[serde(default = "default_stt_provider")]
    pub stt_provider: String,
    #[serde(default = "default_stt_model")]
    pub stt_model: String,
    #[serde(default)]
    pub stt_base_url: Option<String>,
    #[serde(default = "default_tts_provider")]
    pub tts_provider: String,
    #[serde(default = "default_tts_voice")]
    pub tts_voice: String,
    #[serde(default)]
    pub tts_base_url: Option<String>,
    #[serde(default = "default_vad_rms")]
    pub vad_rms_threshold: f32,
    #[serde(default = "default_barge_in")]
    pub barge_in_enabled: bool,
}

fn default_wake_words() -> Vec<String> {
    vec!["hey hermes".to_string()]
}
fn default_stt_provider() -> String {
    "openai".to_string()
}
fn default_stt_model() -> String {
    "whisper-1".to_string()
}
fn default_tts_provider() -> String {
    "openai".to_string()
}
fn default_tts_voice() -> String {
    "alloy".to_string()
}
fn default_vad_rms() -> f32 {
    0.02
}
fn default_barge_in() -> bool {
    true
}

impl Default for VoicePipelineConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            wake_words: default_wake_words(),
            stt_provider: default_stt_provider(),
            stt_model: default_stt_model(),
            stt_base_url: None,
            tts_provider: default_tts_provider(),
            tts_voice: default_tts_voice(),
            tts_base_url: None,
            vad_rms_threshold: default_vad_rms(),
            barge_in_enabled: default_barge_in(),
        }
    }
}

/// Native OS process-tree sandbox & service configuration (`extensions.os`, Fase 15).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsSandboxConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_os_kill_on_close")]
    pub kill_on_close: bool,
    #[serde(default)]
    pub max_memory_mb: Option<u64>,
    #[serde(default)]
    pub max_active_processes: Option<u32>,
}

fn default_os_kill_on_close() -> bool {
    true
}

impl Default for OsSandboxConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            kill_on_close: default_os_kill_on_close(),
            max_memory_mb: None,
            max_active_processes: None,
        }
    }
}

/// WebAssembly plugin sandbox configuration (`extensions.wasm`, Fase 14).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmSandboxConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub plugins_dir: Option<String>,
    #[serde(default = "default_wasm_max_memory_mb")]
    pub default_max_memory_mb: u64,
    #[serde(default = "default_wasm_max_fuel")]
    pub default_max_fuel: u64,
    #[serde(default = "default_wasm_timeout_ms")]
    pub default_timeout_ms: u64,
}

fn default_wasm_max_memory_mb() -> u64 {
    32
}
fn default_wasm_max_fuel() -> u64 {
    10_000_000
}
fn default_wasm_timeout_ms() -> u64 {
    5_000
}

impl Default for WasmSandboxConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            plugins_dir: None,
            default_max_memory_mb: default_wasm_max_memory_mb(),
            default_max_fuel: default_wasm_max_fuel(),
            default_timeout_ms: default_wasm_timeout_ms(),
        }
    }
}

/// Hybrid Semantic Memory configuration (`extensions.semantic`, Fase 13).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticMemoryConfig {
    #[serde(default)]
    pub enabled: bool,
    /// `"local_hash"` (pure-Rust offline default) or `"openai_compat"`.
    #[serde(default = "default_semantic_provider")]
    pub provider: String,
    #[serde(default = "default_semantic_model")]
    pub model: String,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default = "default_semantic_dims")]
    pub dimensions: usize,
    /// RRF semantic weight `alpha` in `[0.0, 1.0]` (`1.0 - alpha` is FTS5 weight).
    #[serde(default = "default_rrf_alpha")]
    pub rrf_alpha: f64,
    /// RRF smoothing constant `k` (default `60.0`).
    #[serde(default = "default_rrf_k")]
    pub rrf_k: f64,
}

fn default_semantic_provider() -> String {
    "local_hash".to_string()
}
fn default_semantic_model() -> String {
    "local-hash-v1".to_string()
}
fn default_semantic_dims() -> usize {
    256
}
fn default_rrf_alpha() -> f64 {
    0.5
}
fn default_rrf_k() -> f64 {
    60.0
}

impl Default for SemanticMemoryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: default_semantic_provider(),
            model: default_semantic_model(),
            base_url: None,
            api_key_env: None,
            dimensions: default_semantic_dims(),
            rrf_alpha: default_rrf_alpha(),
            rrf_k: default_rrf_k(),
        }
    }
}

/// Action taken when a configured budget guardrail is exceeded.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum BudgetExceededAction {
    #[default]
    HardStop,
    DowngradeToModel {
        fallback_model: String,
    },
}

/// Hard budget guardrails configuration (`extensions.budget`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BudgetConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub daily_limit_usd: Option<f64>,
    #[serde(default)]
    pub monthly_limit_usd: Option<f64>,
    #[serde(default)]
    pub per_session_limit_usd: Option<f64>,
    /// Fraction of limit (e.g. 0.8) at which the router proactively downgrades to `fast`.
    #[serde(default = "default_warning_ratio")]
    pub warning_threshold_ratio: f64,
    #[serde(default)]
    pub on_exceeded: BudgetExceededAction,
    /// Optional per-model custom pricing overrides (`model_id -> [input, output, cache_read, cache_write]` USD / 1M tokens).
    #[serde(default)]
    pub custom_pricing: BTreeMap<String, [f64; 4]>,
}

fn default_warning_ratio() -> f64 {
    0.8
}

impl Default for BudgetConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            daily_limit_usd: None,
            monthly_limit_usd: None,
            per_session_limit_usd: None,
            warning_threshold_ratio: default_warning_ratio(),
            on_exceeded: BudgetExceededAction::HardStop,
            custom_pricing: BTreeMap::new(),
        }
    }
}

/// Tier specification for `ModelRouter`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouterTierConfig {
    pub model: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub max_context_chars: Option<usize>,
}

/// Smart Model Router configuration (`extensions.router`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouterConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub fast: Option<RouterTierConfig>,
    #[serde(default)]
    pub balanced: Option<RouterTierConfig>,
    #[serde(default)]
    pub frontier: Option<RouterTierConfig>,
    #[serde(default = "default_escalate_on_error")]
    pub escalate_on_error: bool,
    #[serde(default = "default_escalate_tool_failures")]
    pub escalate_after_tool_failures: usize,
    #[serde(default = "default_frontier_context_chars")]
    pub frontier_context_chars: usize,
}

fn default_escalate_on_error() -> bool {
    true
}
fn default_escalate_tool_failures() -> usize {
    2
}
fn default_frontier_context_chars() -> usize {
    24_000
}

impl Default for RouterConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            fast: None,
            balanced: None,
            frontier: None,
            escalate_on_error: default_escalate_on_error(),
            escalate_after_tool_failures: default_escalate_tool_failures(),
            frontier_context_chars: default_frontier_context_chars(),
        }
    }
}

/// Parse a `.env` file into a sorted key-value map without mutating process env.
/// Automatically strips a leading UTF-8 BOM (`\u{FEFF}`) written by Windows Notepad / PowerShell 5.1.
pub fn load_dotenv_file(path: &Path) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    if !path.exists() {
        return Ok(map);
    }
    let raw_full = fs::read_to_string(path)
        .map_err(|e| HermesError::Config(format!("failed to read {}: {e}", path.display())))?;
    let clean = raw_full.strip_prefix('\u{FEFF}').unwrap_or(&raw_full);
    let cursor = std::io::Cursor::new(clean.as_bytes());
    for item in dotenvy::from_read_iter(cursor) {
        let (k, v) = item.map_err(|e| {
            HermesError::Config(format!("invalid .env entry in {}: {e}", path.display()))
        })?;
        map.insert(k, v);
    }
    Ok(map)
}
