//! `hermes-cli` library modules: CLI parser, 71 subcommand handlers, 87 slash commands,
//! 9 built-in skins + OSC 11 detector, interactive OAuth, and 5-transport builder.

pub mod acp;
pub mod cli;
pub mod oauth;
pub mod session_rules_imports;
pub mod skins;
pub mod slash;
pub mod subcommands;
pub mod tui;
pub mod tui_gateway;

use std::collections::BTreeMap;
use std::sync::Arc;

use hermes_providers::ProviderTransport;
use hermes_providers::anthropic::{AnthropicConfig, AnthropicTransport};
use hermes_providers::bedrock::{BedrockConfig, BedrockTransport};
use hermes_providers::chat_completions::{ChatCompletionsConfig, ChatCompletionsTransport};
use hermes_providers::external_process::ExternalProcessTransport;
use hermes_providers::registry::find_provider;
use hermes_providers::responses_api::{ResponsesApiConfig, ResponsesApiTransport};
use hermes_types::config::HermesConfig;
use hermes_types::wire::ApiMode;

/// Build any of the 5 `ProviderTransport` implementations (`ChatCompletions`,
/// `AnthropicMessages`, `CodexResponses`, `BedrockConverse`, `ExternalProcess`).
pub fn build_transport(
    cfg: &HermesConfig,
    provider_override: Option<&str>,
    base_url_override: Option<&str>,
    dotenv: &BTreeMap<String, String>,
) -> Result<Arc<dyn ProviderTransport>, String> {
    let provider_name = provider_override
        .unwrap_or(&cfg.model.provider)
        .trim()
        .to_ascii_lowercase();
    let profile = if provider_name.is_empty() || provider_name == "auto" {
        None
    } else {
        find_provider(&provider_name)
    };

    let base_url = base_url_override
        .map(str::to_string)
        .or_else(|| {
            std::env::var("OPENAI_BASE_URL")
                .ok()
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            if !cfg.model.base_url.trim().is_empty() && provider_override.is_none() {
                Some(cfg.model.base_url.clone())
            } else {
                profile.map(|p| p.base_url.to_string())
            }
        })
        .unwrap_or_else(|| cfg.model.base_url.clone());

    let lookup_env = |key: &str| -> Option<String> {
        std::env::var(key)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| dotenv.get(key).cloned().filter(|v| !v.trim().is_empty()))
    };

    let api_key = cfg
        .model
        .api_key
        .clone()
        .filter(|k| !k.trim().is_empty())
        .or_else(|| profile.and_then(|p| p.env_vars.iter().find_map(|var| lookup_env(var))))
        .or_else(|| lookup_env("OPENROUTER_API_KEY"))
        .or_else(|| lookup_env("OPENAI_API_KEY"))
        .or_else(|| lookup_env("ANTHROPIC_API_KEY"));

    let api_mode = profile.map_or(ApiMode::ChatCompletions, |p| p.api_mode);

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
