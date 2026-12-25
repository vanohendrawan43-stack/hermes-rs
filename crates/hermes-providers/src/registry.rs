//! Registry of all 37 bundled model-provider plugins (+ sub-variants) mirrored 1:1
//! from `reference/hermes-agent/plugins/model-providers/`.

use std::collections::HashMap;

use hermes_types::wire::ApiMode;
use serde::{Deserialize, Serialize};

/// Authentication mechanism for a provider profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthType {
    ApiKey,
    OAuthDeviceCode,
    OAuthExternal,
    AwsSdk,
    Vertex,
    None,
}

/// Metadata describing a single LLM provider profile (`providers/base.py::ProviderProfile`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderProfile {
    pub name: &'static str,
    pub display_name: &'static str,
    pub aliases: &'static [&'static str],
    pub api_mode: ApiMode,
    pub auth_type: AuthType,
    pub env_vars: &'static [&'static str],
    pub base_url: &'static str,
    pub default_aux_model: Option<&'static str>,
}

/// Complete static catalog of all 37 bundled model-provider plugins (plus variants).
pub const BUNDLED_PROVIDERS: &[ProviderProfile] = &[
    // 1. actual
    ProviderProfile {
        name: "actual",
        display_name: "Actual Computer",
        aliases: &[],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["ACTUAL_API_KEY"],
        base_url: "https://api.actual.inc/v1",
        default_aux_model: None,
    },
    // 2. ai-gateway
    ProviderProfile {
        name: "ai-gateway",
        display_name: "Vercel AI Gateway",
        aliases: &["vercel", "vercel-ai-gateway", "ai_gateway", "aigateway"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["AI_GATEWAY_API_KEY"],
        base_url: "https://ai-gateway.vercel.sh/v1",
        default_aux_model: None,
    },
    // 3. alibaba (+ cn, token-plan, token-plan-cn)
    ProviderProfile {
        name: "alibaba",
        display_name: "Alibaba Cloud DashScope",
        aliases: &["dashscope", "alibaba-cloud", "qwen-dashscope", "aliyun"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["DASHSCOPE_API_KEY"],
        base_url: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
        default_aux_model: None,
    },
    ProviderProfile {
        name: "alibaba-cn",
        display_name: "Alibaba Cloud DashScope (China)",
        aliases: &["dashscope-cn", "alibaba-cloud-cn"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["DASHSCOPE_API_KEY"],
        base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1",
        default_aux_model: None,
    },
    ProviderProfile {
        name: "alibaba-token-plan",
        display_name: "Alibaba Cloud (Token Plan)",
        aliases: &["dashscope-token-plan"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["ALIBABA_TOKEN_PLAN_API_KEY"],
        base_url: "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1",
        default_aux_model: None,
    },
    ProviderProfile {
        name: "alibaba-token-plan-cn",
        display_name: "Alibaba Cloud (Token Plan, China)",
        aliases: &["dashscope-token-plan-cn"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &[
            "ALIBABA_TOKEN_PLAN_CN_API_KEY",
            "ALIBABA_TOKEN_PLAN_API_KEY",
        ],
        base_url: "https://token-plan.cn-beijing.maas.aliyuncs.com/compatible-mode/v1",
        default_aux_model: None,
    },
    // 4. alibaba-coding-plan (+ cn)
    ProviderProfile {
        name: "alibaba-coding-plan",
        display_name: "Alibaba Cloud (Coding Plan)",
        aliases: &["alibaba_coding", "alibaba-coding", "dashscope-coding"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["ALIBABA_CODING_PLAN_API_KEY", "DASHSCOPE_API_KEY"],
        base_url: "https://coding-intl.dashscope.aliyuncs.com/v1",
        default_aux_model: None,
    },
    ProviderProfile {
        name: "alibaba-coding-plan-cn",
        display_name: "Alibaba Cloud (Coding Plan, China)",
        aliases: &["alibaba-coding-cn", "dashscope-coding-cn"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &[
            "ALIBABA_CODING_PLAN_CN_API_KEY",
            "ALIBABA_CODING_PLAN_API_KEY",
            "DASHSCOPE_API_KEY",
        ],
        base_url: "https://coding.dashscope.aliyuncs.com/v1",
        default_aux_model: None,
    },
    // 5. anthropic
    ProviderProfile {
        name: "anthropic",
        display_name: "Anthropic",
        aliases: &["claude", "claude-oauth", "claude-code"],
        api_mode: ApiMode::AnthropicMessages,
        auth_type: AuthType::ApiKey,
        env_vars: &[
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
        ],
        base_url: "https://api.anthropic.com",
        default_aux_model: Some("claude-haiku-4-5-20251001"),
    },
    // 6. arcee
    ProviderProfile {
        name: "arcee",
        display_name: "Arcee AI",
        aliases: &["arcee-ai", "arceeai"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["ARCEEAI_API_KEY"],
        base_url: "https://api.arcee.ai/api/v1",
        default_aux_model: None,
    },
    // 7. azure-foundry
    ProviderProfile {
        name: "azure-foundry",
        display_name: "Azure Foundry",
        aliases: &["azure", "azure-ai-foundry", "azure-ai"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["AZURE_FOUNDRY_API_KEY"],
        base_url: "",
        default_aux_model: None,
    },
    // 8. bedrock
    ProviderProfile {
        name: "bedrock",
        display_name: "AWS Bedrock",
        aliases: &["aws", "aws-bedrock", "amazon-bedrock", "amazon"],
        api_mode: ApiMode::BedrockConverse,
        auth_type: AuthType::AwsSdk,
        env_vars: &[],
        base_url: "https://bedrock-runtime.us-east-1.amazonaws.com",
        default_aux_model: None,
    },
    // 9. commandcode (+ anthropic)
    ProviderProfile {
        name: "commandcode",
        display_name: "CommandCode",
        aliases: &["commandcode-chat"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["COMMANDCODE_API_KEY"],
        base_url: "https://api.commandcode.ai/provider/v1",
        default_aux_model: None,
    },
    ProviderProfile {
        name: "commandcode-anthropic",
        display_name: "CommandCode (Anthropic)",
        aliases: &["commandcode-claude"],
        api_mode: ApiMode::AnthropicMessages,
        auth_type: AuthType::ApiKey,
        env_vars: &["COMMANDCODE_API_KEY"],
        base_url: "https://api.commandcode.ai/provider/v1",
        default_aux_model: None,
    },
    // 10. custom (Ollama, vLLM, llama.cpp, generic OpenAI-compatible)
    ProviderProfile {
        name: "custom",
        display_name: "Custom / Local",
        aliases: &[
            "ollama",
            "local",
            "vllm",
            "llamacpp",
            "llama.cpp",
            "llama-cpp",
            "openai-api",
            "openai",
        ],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["OPENAI_API_KEY"],
        base_url: "https://api.openai.com/v1",
        default_aux_model: None,
    },
    // 11. deepinfra
    ProviderProfile {
        name: "deepinfra",
        display_name: "DeepInfra",
        aliases: &["deep-infra", "deepinfra-ai"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["DEEPINFRA_API_KEY"],
        base_url: "https://api.deepinfra.com/v1/openai",
        default_aux_model: None,
    },
    // 12. deepseek
    ProviderProfile {
        name: "deepseek",
        display_name: "DeepSeek",
        aliases: &["deepseek-chat", "deep-seek"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["DEEPSEEK_API_KEY"],
        base_url: "https://api.deepseek.com/v1",
        default_aux_model: None,
    },
    // 13. fireworks
    ProviderProfile {
        name: "fireworks",
        display_name: "Fireworks AI",
        aliases: &["fireworks-ai", "fw"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["FIREWORKS_API_KEY"],
        base_url: "https://api.fireworks.ai/inference/v1",
        default_aux_model: None,
    },
    // 14. gmi
    ProviderProfile {
        name: "gmi",
        display_name: "GMI Cloud",
        aliases: &["gmi-cloud", "gmicloud"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["GMI_API_KEY"],
        base_url: "https://api.gmi-serving.com/v1",
        default_aux_model: None,
    },
    // 15. huggingface
    ProviderProfile {
        name: "huggingface",
        display_name: "HuggingFace",
        aliases: &["hf", "hugging-face", "huggingface-hub"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["HF_TOKEN"],
        base_url: "https://router.huggingface.co/v1",
        default_aux_model: None,
    },
    // 16. kilocode
    ProviderProfile {
        name: "kilocode",
        display_name: "KiloCode",
        aliases: &["kilo-code", "kilo", "kilo-gateway"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["KILOCODE_API_KEY"],
        base_url: "https://api.kilo.ai/api/gateway",
        default_aux_model: Some("google/gemini-3.6-flash"),
    },
    // 17. kimi-coding (+ cn)
    ProviderProfile {
        name: "kimi-coding",
        display_name: "Kimi / Moonshot AI",
        aliases: &["kimi", "moonshot"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["KIMI_API_KEY"],
        base_url: "https://api.moonshot.ai/v1",
        default_aux_model: None,
    },
    ProviderProfile {
        name: "kimi-coding-cn",
        display_name: "Kimi / Moonshot AI (China)",
        aliases: &["kimi-cn", "moonshot-cn"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["KIMI_CN_API_KEY"],
        base_url: "https://api.moonshot.cn/v1",
        default_aux_model: None,
    },
    // 18. lmstudio
    ProviderProfile {
        name: "lmstudio",
        display_name: "LM Studio",
        aliases: &["lm-studio"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["LM_API_KEY"],
        base_url: "http://127.0.0.1:1234/v1",
        default_aux_model: None,
    },
    // 19. meta-ai
    ProviderProfile {
        name: "meta-ai",
        display_name: "Meta Model API",
        aliases: &["meta", "muse", "muse-spark", "model-api", "msl"],
        api_mode: ApiMode::CodexResponses,
        auth_type: AuthType::ApiKey,
        env_vars: &["MODEL_API_KEY", "META_API_KEY", "META_MODEL_API_KEY"],
        base_url: "https://api.meta.ai/v1",
        default_aux_model: None,
    },
    // 20. minimax (+ cn, oauth)
    ProviderProfile {
        name: "minimax",
        display_name: "MiniMax",
        aliases: &["mini-max"],
        api_mode: ApiMode::AnthropicMessages,
        auth_type: AuthType::ApiKey,
        env_vars: &["MINIMAX_API_KEY"],
        base_url: "https://api.minimax.io/anthropic",
        default_aux_model: Some("MiniMax-M3"),
    },
    ProviderProfile {
        name: "minimax-cn",
        display_name: "MiniMax (China)",
        aliases: &["minimax-china", "minimax_cn"],
        api_mode: ApiMode::AnthropicMessages,
        auth_type: AuthType::ApiKey,
        env_vars: &["MINIMAX_CN_API_KEY"],
        base_url: "https://api.minimaxi.com/anthropic",
        default_aux_model: Some("MiniMax-M3"),
    },
    ProviderProfile {
        name: "minimax-oauth",
        display_name: "MiniMax (OAuth)",
        aliases: &["minimax_oauth", "minimax-portal", "minimax-global"],
        api_mode: ApiMode::AnthropicMessages,
        auth_type: AuthType::OAuthExternal,
        env_vars: &[],
        base_url: "https://api.minimax.io/anthropic",
        default_aux_model: Some("MiniMax-M2.7"),
    },
    // 21. nebius-token-factory
    ProviderProfile {
        name: "nebius-token-factory",
        display_name: "Nebius Token Factory",
        aliases: &["nebius"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["NEBIUS_API_KEY", "NEBIUS_TOKEN_FACTORY_API_KEY"],
        base_url: "https://api.tokenfactory.nebius.com/v1",
        default_aux_model: None,
    },
    // 22. nous
    ProviderProfile {
        name: "nous",
        display_name: "Nous Research",
        aliases: &["nous-portal", "nousresearch", "nous-api"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::OAuthDeviceCode,
        env_vars: &["NOUS_API_KEY"],
        base_url: "https://inference-api.nousresearch.com/v1",
        default_aux_model: None,
    },
    // 23. novita
    ProviderProfile {
        name: "novita",
        display_name: "NovitaAI",
        aliases: &["novita-ai", "novitaai"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["NOVITA_API_KEY"],
        base_url: "https://api.novita.ai/openai/v1",
        default_aux_model: None,
    },
    // 24. nvidia
    ProviderProfile {
        name: "nvidia",
        display_name: "NVIDIA NIM",
        aliases: &["nvidia-nim", "nim", "build-nvidia", "nemotron"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["NVIDIA_API_KEY"],
        base_url: "https://integrate.api.nvidia.com/v1",
        default_aux_model: None,
    },
    // 25. ollama-cloud
    ProviderProfile {
        name: "ollama-cloud",
        display_name: "Ollama Cloud",
        aliases: &["ollama_cloud"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["OLLAMA_API_KEY"],
        base_url: "https://ollama.com/v1",
        default_aux_model: Some("nemotron-3-nano:30b"),
    },
    // 26. openai-codex
    ProviderProfile {
        name: "openai-codex",
        display_name: "OpenAI Codex",
        aliases: &["codex", "openai_codex"],
        api_mode: ApiMode::CodexResponses,
        auth_type: AuthType::OAuthExternal,
        env_vars: &[],
        base_url: "https://chatgpt.com/backend-api/codex",
        default_aux_model: None,
    },
    // 27. opencode-zen (+ opencode-go)
    ProviderProfile {
        name: "opencode-zen",
        display_name: "OpenCode Zen",
        aliases: &["opencode", "opencode_zen", "zen"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["OPENCODE_ZEN_API_KEY"],
        base_url: "https://opencode.ai/zen/v1",
        default_aux_model: None,
    },
    ProviderProfile {
        name: "opencode-go",
        display_name: "OpenCode Go",
        aliases: &["opencode_go", "go", "opencode-go-sub"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["OPENCODE_GO_API_KEY"],
        base_url: "https://opencode.ai/zen/go/v1",
        default_aux_model: None,
    },
    // 28. openrouter
    ProviderProfile {
        name: "openrouter",
        display_name: "OpenRouter",
        aliases: &["or"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["OPENROUTER_API_KEY"],
        base_url: "https://openrouter.ai/api/v1",
        default_aux_model: None,
    },
    // 29. qwen-oauth
    ProviderProfile {
        name: "qwen-oauth",
        display_name: "Qwen Portal",
        aliases: &["qwen", "qwen-portal", "qwen-cli"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::OAuthExternal,
        env_vars: &["QWEN_API_KEY"],
        base_url: "https://portal.qwen.ai/v1",
        default_aux_model: None,
    },
    // 30. router (Ramp Router)
    ProviderProfile {
        name: "router",
        display_name: "Ramp Router",
        aliases: &["ramp-router", "ramp", "router.com"],
        api_mode: ApiMode::CodexResponses,
        auth_type: AuthType::ApiKey,
        env_vars: &["RAMP_ROUTER_API_KEY", "ROUTER_API_KEY"],
        base_url: "https://api.router.com/v1",
        default_aux_model: None,
    },
    // 31. stepfun
    ProviderProfile {
        name: "stepfun",
        display_name: "StepFun",
        aliases: &["step", "stepfun-coding-plan"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["STEPFUN_API_KEY"],
        base_url: "https://api.stepfun.ai/step_plan/v1",
        default_aux_model: Some("step-3.5-flash"),
    },
    // 32. tencent-tokenhub
    ProviderProfile {
        name: "tencent-tokenhub",
        display_name: "Tencent TokenHub",
        aliases: &["tokenhub"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["TOKENHUB_API_KEY"],
        base_url: "https://api.tokenhub.tencent.com/v1",
        default_aux_model: None,
    },
    // 33. upstage
    ProviderProfile {
        name: "upstage",
        display_name: "Upstage Solar",
        aliases: &["solar"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["UPSTAGE_API_KEY"],
        base_url: "https://api.upstage.ai/v1",
        default_aux_model: None,
    },
    // 34. vertex
    ProviderProfile {
        name: "vertex",
        display_name: "Google Vertex AI",
        aliases: &["google-vertex", "vertex-ai", "gcp-vertex", "vertexai"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::Vertex,
        env_vars: &[],
        base_url: "https://aiplatform.googleapis.com",
        default_aux_model: Some("google/gemini-3.6-flash"),
    },
    // 35. xai
    ProviderProfile {
        name: "xai",
        display_name: "xAI (Grok)",
        aliases: &["grok", "x-ai", "x.ai"],
        api_mode: ApiMode::CodexResponses,
        auth_type: AuthType::ApiKey,
        env_vars: &["XAI_API_KEY"],
        base_url: "https://api.x.ai/v1",
        default_aux_model: None,
    },
    // 36. xiaomi
    ProviderProfile {
        name: "xiaomi",
        display_name: "Xiaomi MiMo",
        aliases: &["mimo", "xiaomi-mimo"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["XIAOMI_API_KEY"],
        base_url: "https://api.xiaomimimo.com/v1",
        default_aux_model: None,
    },
    // 37. zai
    ProviderProfile {
        name: "zai",
        display_name: "Z.AI (GLM)",
        aliases: &["glm", "z-ai", "z.ai", "zhipu"],
        api_mode: ApiMode::ChatCompletions,
        auth_type: AuthType::ApiKey,
        env_vars: &["GLM_API_KEY", "ZAI_API_KEY", "Z_AI_API_KEY"],
        base_url: "https://api.z.ai/api/paas/v4",
        default_aux_model: None,
    },
];

/// Lookup a provider profile by canonical name or case-insensitive alias.
pub fn find_provider(name_or_alias: &str) -> Option<&'static ProviderProfile> {
    let needle = name_or_alias.trim().to_ascii_lowercase();
    BUNDLED_PROVIDERS.iter().find(|p| {
        p.name == needle
            || p.aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(&needle))
    })
}

/// Auto-detect the first configured provider from an environment map.
pub fn auto_detect_provider(env: &HashMap<String, String>) -> Option<&'static ProviderProfile> {
    // Priority order matching Hermes auto-detection: OpenRouter, Anthropic, Nous, OpenAI/custom, then catalog.
    let priority = [
        "openrouter",
        "anthropic",
        "nous",
        "xai",
        "deepseek",
        "custom",
    ];
    for name in priority {
        if let Some(p) = find_provider(name)
            && p.env_vars
                .iter()
                .any(|var| env.get(*var).is_some_and(|v| !v.trim().is_empty()))
        {
            return Some(p);
        }
    }
    BUNDLED_PROVIDERS.iter().find(|p| {
        p.env_vars
            .iter()
            .any(|var| env.get(*var).is_some_and(|v| !v.trim().is_empty()))
    })
}
