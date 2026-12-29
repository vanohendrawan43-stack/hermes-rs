//! `hermes-cli` library modules: CLI parser, 71 subcommand handlers, 87 slash commands,
//! 9 built-in skins + OSC 11 detector, interactive OAuth, 5-transport builder, and unified
//! production `AgentFactory`.

pub mod acp;
pub mod agent_factory;
pub mod cli;
pub mod oauth;
pub mod session_rules_imports;
pub mod skins;
pub mod slash;
pub mod subcommands;
pub mod tui;
pub mod tui_gateway;
pub mod updater;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use hermes_providers::ProviderTransport;
use hermes_providers::anthropic::{AnthropicConfig, AnthropicTransport};
use hermes_providers::auth::CredentialPool;
use hermes_providers::bedrock::{BedrockConfig, BedrockTransport};
use hermes_providers::chat_completions::{ChatCompletionsConfig, ChatCompletionsTransport};
use hermes_providers::external_process::ExternalProcessTransport;
use hermes_providers::registry::{auto_detect_provider, find_provider};
use hermes_providers::responses_api::{ResponsesApiConfig, ResponsesApiTransport};
use hermes_types::config::{HermesConfig, load_dotenv_file};
use hermes_types::paths::HermesPaths;
use hermes_types::redaction::log_stderr;
use hermes_types::wire::ApiMode;

use crate::oauth::AuthStore;

/// Load `$HERMES_HOME/.env` and merge with process environment variables (OS env wins over `.env`).
pub fn merged_env_map(paths: &HermesPaths) -> BTreeMap<String, String> {
    let mut map = match load_dotenv_file(&paths.env_path()) {
        Ok(m) => m,
        Err(e) => {
            log_stderr(
                "WARN",
                "config",
                &format!("failed to parse {}: {e}", paths.env_path().display()),
            );
            BTreeMap::new()
        }
    };
    for (k, v) in std::env::vars() {
        map.insert(k, v);
    }
    map
}

/// Lookup an environment variable checking OS process env first, then `dotenv`.
pub fn lookup_env_key(key: &str, dotenv: &BTreeMap<String, String>) -> Option<String> {
    std::env::var(key)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| dotenv.get(key).cloned().filter(|v| !v.trim().is_empty()))
}

/// Build any of the 5 `ProviderTransport` implementations (`ChatCompletions`,
/// `AnthropicMessages`, `CodexResponses`, `BedrockConverse`, `ExternalProcess`).
///
/// Resolution rules (Wave 2A):
/// 1. Checks BOTH `std::env` and `dotenv` for `OPENAI_BASE_URL` and API keys.
/// 2. When `OPENAI_BASE_URL` is set (and no explicit `--provider` override was given),
///    uses `OPENAI_BASE_URL`, prioritizes `OPENAI_API_KEY` ahead of `OPENROUTER_API_KEY`,
///    and selects `ApiMode::ChatCompletions`.
/// 3. Respects custom `cfg.providers` entries and `cfg.model.explicit_base_url()` so the
///    default OpenRouter URL never hijacks another `model.provider` in `config.yaml`.
/// 4. Falls back to `AuthStore` (`auth.json`) credentials when env vars are unset.
pub fn build_transport(
    cfg: &HermesConfig,
    provider_override: Option<&str>,
    base_url_override: Option<&str>,
    dotenv: &BTreeMap<String, String>,
) -> Result<Arc<dyn ProviderTransport>, String> {
    let lookup_env = |key: &str| -> Option<String> { lookup_env_key(key, dotenv) };

    let provider_name = provider_override
        .unwrap_or(&cfg.model.provider)
        .trim()
        .to_ascii_lowercase();
    let custom_provider = cfg.providers.get(&provider_name);
    let profile = if provider_name.is_empty() || provider_name == "auto" {
        let mut env_hash: HashMap<String, String> =
            dotenv.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        for (k, v) in std::env::vars() {
            env_hash.insert(k, v);
        }
        auto_detect_provider(&env_hash)
    } else {
        find_provider(&provider_name)
    };

    let openai_base_url = lookup_env("OPENAI_BASE_URL");
    let using_openai_compat_override =
        base_url_override.is_none() && provider_override.is_none() && openai_base_url.is_some();

    let base_url = base_url_override
        .map(str::to_string)
        .or_else(|| {
            if provider_override.is_none() {
                openai_base_url.clone()
            } else {
                None
            }
        })
        .or_else(|| {
            custom_provider
                .and_then(|cp| cp.base_url.clone())
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            if provider_override.is_none() {
                cfg.model.explicit_base_url().map(str::to_string)
            } else {
                None
            }
        })
        .or_else(|| profile.map(|p| p.base_url.to_string()))
        .unwrap_or_else(|| cfg.model.base_url.clone());

    // Optional AuthStore lookup (best-effort, non-fatal if home unavailable).
    let auth_store_token = HermesPaths::resolve(None).ok().and_then(|paths| {
        let store = AuthStore::load(&paths.home().join("auth.json"));
        let lookup_name = if using_openai_compat_override {
            "openai"
        } else if provider_name.is_empty() || provider_name == "auto" {
            "openrouter"
        } else {
            provider_name.as_str()
        };
        store
            .providers
            .get(lookup_name)
            .map(|c| c.access_token.clone())
            .filter(|t| !t.trim().is_empty())
    });

    let raw_api_key = if using_openai_compat_override {
        lookup_env("OPENAI_API_KEY")
            .or_else(|| cfg.model.api_key.clone().filter(|k| !k.trim().is_empty()))
            .or(auth_store_token)
            .or_else(|| lookup_env("OPENROUTER_API_KEY"))
            .or_else(|| lookup_env("ANTHROPIC_API_KEY"))
    } else {
        cfg.model
            .api_key
            .clone()
            .filter(|k| !k.trim().is_empty())
            .or_else(|| {
                custom_provider
                    .and_then(|cp| cp.api_key.clone())
                    .filter(|k| !k.trim().is_empty())
            })
            .or_else(|| profile.and_then(|p| p.env_vars.iter().find_map(|var| lookup_env(var))))
            .or(auth_store_token)
            .or_else(|| lookup_env("OPENROUTER_API_KEY"))
            .or_else(|| lookup_env("OPENAI_API_KEY"))
            .or_else(|| lookup_env("ANTHROPIC_API_KEY"))
    };

    // Route through CredentialPool when comma-separated keys or HERMES_API_KEYS are provided.
    let api_key = {
        let mut pool_keys: Vec<String> = Vec::new();
        if let Some(ref k) = raw_api_key {
            for part in k.split(',') {
                let t = part.trim();
                if !t.is_empty() {
                    pool_keys.push(t.to_string());
                }
            }
        }
        if let Some(extra_keys) = lookup_env("HERMES_API_KEYS") {
            for part in extra_keys.split(',') {
                let t = part.trim();
                if !t.is_empty() {
                    pool_keys.push(t.to_string());
                }
            }
        }
        if pool_keys.is_empty() {
            None
        } else {
            let pool = CredentialPool::new(pool_keys);
            pool.acquire().ok().map(|z| z.to_string())
        }
    };

    let api_mode = if using_openai_compat_override {
        ApiMode::ChatCompletions
    } else if let Some(cp_mode) = custom_provider.and_then(|cp| cp.api_mode) {
        cp_mode
    } else {
        profile.map_or(ApiMode::ChatCompletions, |p| p.api_mode)
    };

    match api_mode {
        ApiMode::AnthropicMessages => {
            let key = api_key.unwrap_or_default();
            let mut ac = AnthropicConfig::new(base_url, key);
            ac.default_headers = cfg.model.default_headers.clone();
            let transport = AnthropicTransport::new(ac).map_err(|e| e.to_string())?;
            Ok(Arc::new(transport))
        }
        ApiMode::CodexResponses => {
            let rc = ResponsesApiConfig::new(base_url, api_key);
            let transport = ResponsesApiTransport::new(rc).map_err(|e| e.to_string())?;
            Ok(Arc::new(transport))
        }
        ApiMode::BedrockConverse => {
            let mut bc = BedrockConfig::from_env().unwrap_or_else(|_| {
                BedrockConfig::new(
                    lookup_env("AWS_REGION").unwrap_or_else(|| "us-east-1".to_string()),
                    lookup_env("AWS_ACCESS_KEY_ID").unwrap_or_default(),
                    lookup_env("AWS_SECRET_ACCESS_KEY").unwrap_or_default(),
                )
            });
            if let Some(ep) = base_url_override {
                bc.endpoint_override = Some(ep.to_string());
            }
            let transport = BedrockTransport::new(bc).map_err(|e| e.to_string())?;
            Ok(Arc::new(transport))
        }
        ApiMode::ExternalProcess => {
            let cmd = lookup_env("HERMES_EXTERNAL_PROVIDER_CMD")
                .unwrap_or_else(|| "hermes-acp".to_string());
            Ok(Arc::new(ExternalProcessTransport::new(cmd, Vec::new())))
        }
        ApiMode::ChatCompletions => {
            let mut cc = ChatCompletionsConfig::new(base_url, api_key);
            cc.default_headers = cfg.model.default_headers.clone();
            let transport = ChatCompletionsTransport::new(cc).map_err(|e| e.to_string())?;
            Ok(Arc::new(transport))
        }
    }
}
