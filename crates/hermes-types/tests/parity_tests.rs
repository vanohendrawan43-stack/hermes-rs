#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use chrono::{TimeZone, Utc};
use hermes_types::config::{HermesConfig, load_dotenv_file};
use hermes_types::constants::{
    CONFIG_VERSION, INDICATOR_STYLES, VALID_REASONING_EFFORTS, is_valid_profile_id,
    openrouter_variant_base,
};
use hermes_types::paths::{HermesPaths, profile_layout_name, profile_layout_root};
use hermes_types::redaction::{
    REDACT_WALK_DEPTH_MARKER, REDACT_WALK_MAX_DEPTH, RedactMode, Redactor, mask_token,
    mask_token_nonreusable,
};
use hermes_types::secrets::{LocalSecretStore, SecretError, SecretLevel, SecretStore};
use hermes_types::session_rules::{
    DEFAULT_HEX_LEN, created_surface, is_known_session_id, new_session_id, repair_message_sequence,
};
use hermes_types::wire::{
    ApiMode, FinishReason, Message, Role, TokenUsage, ToolCall, ToolCallFunction,
};
use serde_json::{Value, json};
use tempfile::TempDir;

#[test]
fn test_constants_parity() {
    assert_eq!(CONFIG_VERSION, 61);
    assert_eq!(INDICATOR_STYLES, &["ascii", "emoji", "kaomoji", "unicode"]);
    assert_eq!(
        VALID_REASONING_EFFORTS,
        &[
            "minimal",
            "low",
            "medium",
            "high",
            "xhigh",
            "max",
            "ultra",
            "persistent"
        ]
    );

    assert_eq!(
        openrouter_variant_base("x-ai/grok-4:nitro"),
        Some("x-ai/grok-4")
    );
    assert_eq!(
        openrouter_variant_base("anthropic/claude-opus-4.6:EXACTO"),
        Some("anthropic/claude-opus-4.6")
    );
    assert_eq!(openrouter_variant_base("x-ai/grok-4:free"), None);
    assert_eq!(openrouter_variant_base("x-ai/grok-4"), None);

    assert!(is_valid_profile_id("work"));
    assert!(is_valid_profile_id("prod_agent-01"));
    assert!(!is_valid_profile_id(""));
    assert!(!is_valid_profile_id("-invalid"));
    assert!(!is_valid_profile_id("UpperCase"));
    assert!(!is_valid_profile_id("has space"));
}

#[test]
fn test_paths_and_profile_resolution() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("hermes-root");
    fs::create_dir_all(&root).unwrap();

    let mut env = HashMap::new();
    env.insert(
        "HERMES_HOME".to_string(),
        root.to_string_lossy().to_string(),
    );

    let default_paths = HermesPaths::resolve_with_env(None, &env).unwrap();
    assert_eq!(default_paths.home(), root.as_path());
    assert_eq!(default_paths.profile_name(), None);
    assert_eq!(default_paths.state_db_path(), root.join("state.db"));
    assert_eq!(
        default_paths.memory_md_path(),
        root.join("memories").join("MEMORY.md")
    );
    assert_eq!(
        default_paths.user_md_path(),
        root.join("memories").join("USER.md")
    );

    // Named profile
    let work = HermesPaths::resolve_with_env(Some("work"), &env).unwrap();
    assert_eq!(work.home(), root.join("profiles").join("work").as_path());
    assert_eq!(work.profile_name().as_deref(), Some("work"));
    assert_eq!(work.root(), root);

    // Tombstone refusal
    let deleted_dir = root.join("profiles").join(".deleted");
    fs::create_dir_all(&deleted_dir).unwrap();
    fs::write(deleted_dir.join("retired"), b"").unwrap();
    assert!(HermesPaths::resolve_with_env(Some("retired"), &env).is_err());

    // Lexical profile layout extraction
    let nested = PathBuf::from("/tmp/hermes/profiles/x/../w");
    assert_eq!(profile_layout_name(&nested).as_deref(), Some("w"));
    assert_eq!(profile_layout_root(&nested), PathBuf::from("/tmp/hermes"));
}

#[test]
fn test_golden_config_v61_roundtrip() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let golden_path = manifest_dir
        .join("..")
        .join("..")
        .join("tests")
        .join("golden")
        .join("config_v61.yaml");

    let cfg = HermesConfig::load_from_path(&golden_path).unwrap();
    assert_eq!(cfg.config_version, 61);
    assert_eq!(cfg.database.journal_mode, "wal");
    assert_eq!(cfg.database.wal_autocheckpoint, Some(1000));
    assert_eq!(cfg.database.journal_size_limit, Some(67_108_864));
    assert_eq!(cfg.database.synchronous.as_deref(), Some("FULL"));
    assert_eq!(cfg.model.default, "anthropic/claude-opus-4.6");
    assert_eq!(cfg.model.provider, "auto");
    assert_eq!(cfg.model.context_length, Some(200_000));
    assert_eq!(cfg.memory.memory_char_limit, 2200);
    assert_eq!(cfg.memory.user_char_limit, 1375);
    assert_eq!(cfg.skills.index_desc_limit, 60);
    assert!((cfg.compression.threshold_percent - 0.50).abs() < f64::EPSILON);

    let proxy = cfg.providers.get("my-proxy").unwrap();
    assert_eq!(proxy.api_mode, Some(ApiMode::ChatCompletions));
    assert_eq!(
        proxy.session_affinity_header.as_deref(),
        Some("x-litellm-session-id")
    );

    let mcp = cfg.mcp_servers.get("filesystem").unwrap();
    assert_eq!(mcp.command.as_deref(), Some("npx"));
    assert!(mcp.supports_parallel_tool_calls);

    // Extra plugin sections survive roundtrip losslessly
    assert!(cfg.extra.contains_key("custom_plugin_section"));

    let tmp = TempDir::new().unwrap();
    let out_path = tmp.path().join("config.yaml");
    cfg.save_to_path(&out_path).unwrap();
    let reloaded = HermesConfig::load_from_path(&out_path).unwrap();
    assert_eq!(cfg, reloaded);
}

#[test]
fn test_dotenv_loading() {
    let tmp = TempDir::new().unwrap();
    let env_file = tmp.path().join(".env");
    fs::write(
        &env_file,
        "OPENROUTER_API_KEY=\"sk-or-v1-test1234567890\"\nHERMES_QUIET=true\n",
    )
    .unwrap();
    let map = load_dotenv_file(&env_file).unwrap();
    assert_eq!(
        map.get("OPENROUTER_API_KEY").map(String::as_str),
        Some("sk-or-v1-test1234567890")
    );
    assert_eq!(map.get("HERMES_QUIET").map(String::as_str), Some("true"));
}

#[test]
fn test_finish_reason_normalization_and_usage() {
    assert_eq!(
        FinishReason::from_provider_reason("end_turn", ApiMode::AnthropicMessages),
        FinishReason::Stop
    );
    assert_eq!(
        FinishReason::from_provider_reason("tool_use", ApiMode::AnthropicMessages),
        FinishReason::ToolCalls
    );
    assert_eq!(
        FinishReason::from_provider_reason("max_tokens", ApiMode::AnthropicMessages),
        FinishReason::Length
    );
    assert_eq!(
        FinishReason::from_provider_reason("refusal", ApiMode::AnthropicMessages),
        FinishReason::ContentFilter
    );
    assert_eq!(
        FinishReason::from_provider_reason("guardrail_intervened", ApiMode::BedrockConverse),
        FinishReason::ContentFilter
    );
    assert_eq!(
        FinishReason::from_provider_reason("incomplete", ApiMode::CodexResponses),
        FinishReason::Incomplete
    );
    assert_eq!(
        FinishReason::from_provider_reason("incomplete", ApiMode::ChatCompletions),
        FinishReason::Length
    );

    let mut u = TokenUsage::default();
    u.accumulate(&TokenUsage {
        input_tokens: 100,
        output_tokens: 50,
        cache_read_tokens: 20,
        cache_write_tokens: 10,
        reasoning_tokens: 15,
    });
    assert_eq!(u.total_tokens(), 150);
}

#[test]
fn test_session_rules_ids_surfaces_and_tool_ordering() {
    let dt = Utc.with_ymd_and_hms(2026, 12, 25, 9, 30, 0).unwrap();
    let sid = new_session_id(Some(dt), DEFAULT_HEX_LEN);
    assert!(sid.starts_with("20261225_093000_"));
    assert_eq!(sid.len(), 16 + 6);
    assert!(is_known_session_id(&sid));

    // All 8 SESSION_ID_RECOGNIZERS shapes
    assert!(is_known_session_id("cron_job-1_20261225_093000"));
    assert!(is_known_session_id("bg_093000_a1b2c3"));
    assert!(is_known_session_id("bg_a1b2c3"));
    assert!(is_known_session_id("room_0123456789abcdef0123456789abcdef"));
    assert!(is_known_session_id("api_1735000000_a1b2c3d4"));
    assert!(is_known_session_id("api-0123456789abcdef"));
    assert!(is_known_session_id("run_0123456789abcdef0123456789abcdef"));
    assert!(is_known_session_id("550e8400-e29b-41d4-a716-446655440000"));
    assert!(!is_known_session_id("not-a-session-id"));

    // Surface mapping
    assert_eq!(created_surface(Some("gui")), Some("desktop"));
    assert_eq!(created_surface(Some("cli")), Some("cli"));
    assert_eq!(created_surface(Some("tool")), Some("tool"));
    assert_eq!(created_surface(Some("oneshot")), Some("oneshot"));
    assert_eq!(created_surface(Some("local")), None);
    assert_eq!(created_surface(Some("unknown")), None);
    assert_eq!(created_surface(None), None);

    // Tool result repair: out-of-order concurrent results + stray + unanswered call
    let tc_a = ToolCall {
        id: "call_A".to_string(),
        call_type: "function".to_string(),
        function: ToolCallFunction {
            name: "read_file".to_string(),
            arguments: r#"{"path":"a.rs"}"#.to_string(),
        },
        thought_signature: None,
        extra: Default::default(),
    };
    let tc_b = ToolCall {
        id: "call_B".to_string(),
        call_type: "function".to_string(),
        function: ToolCallFunction {
            name: "read_file".to_string(),
            arguments: r#"{"path":"b.rs"}"#.to_string(),
        },
        thought_signature: None,
        extra: Default::default(),
    };
    let tc_unanswered = ToolCall {
        id: "call_C".to_string(),
        call_type: "function".to_string(),
        function: ToolCallFunction {
            name: "read_file".to_string(),
            arguments: r#"{"path":"c.rs"}"#.to_string(),
        },
        thought_signature: None,
        extra: Default::default(),
    };

    let msgs = vec![
        Message::user("Read a, b, c"),
        Message::assistant_tool_calls(None, vec![tc_a, tc_b, tc_unanswered]),
        // B finished before A in parallel execution, plus a stray call_Z
        Message::tool_result("call_B", "read_file", "contents B"),
        Message::tool_result("call_Z", "read_file", "stray"),
        Message::tool_result("call_A", "read_file", "contents A"),
    ];

    let (repaired, repairs) = repair_message_sequence(msgs);
    assert!(repairs >= 3); // dropped call_Z, pruned call_C, reordered B,A -> A,B
    assert_eq!(repaired.len(), 4);
    assert_eq!(repaired[1].role, Role::Assistant);
    assert_eq!(repaired[1].tool_calls.as_ref().unwrap().len(), 2);
    assert_eq!(repaired[2].tool_call_id.as_deref(), Some("call_A"));
    assert_eq!(repaired[3].tool_call_id.as_deref(), Some("call_B"));
}

#[test]
fn test_redaction_parity() {
    // 18-char floor, 6 head / 4 tail
    assert_eq!(mask_token("short12345"), "***");
    assert_eq!(mask_token("12345678901234567"), "***"); // 17 chars
    assert_eq!(mask_token("123456789012345678"), "123456...5678"); // 18 chars

    assert_eq!(
        mask_token_nonreusable("ghp_1234567890abcdef"),
        "«redacted:ghp_…»"
    );
    assert_eq!(
        mask_token_nonreusable("opaque-secret-value"),
        "«redacted-secret»"
    );

    let redactor = Redactor::new(true);
    redactor.register_secret("my-super-custom-vault-token-9999");

    let text = concat!(
        "key=sk-ant-api03-1234567890abcdef123456 ",
        "gh=ghp_1234567890abcdef1234 ",
        "url=https://api.example.com/v1?api_key=secretqueryvalue123456 ",
        "vault=my-super-custom-vault-token-9999 ",
        "Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9"
    );
    let masked = redactor.redact_text(text);
    assert!(!masked.contains("1234567890abcdef"));
    assert!(!masked.contains("secretqueryvalue"));
    assert!(!masked.contains("my-super-custom-vault-token-9999"));
    assert!(!masked.contains("eyJhbGciOiJIUzI1NiIs"));
    assert!(masked.contains("sk-ant...3456"));

    // Non-reusable mode
    let nonreusable = redactor
        .redact_text_with_mode("token is ghp_1234567890abcdef1234", RedactMode::NonReusable);
    assert_eq!(nonreusable, "token is «redacted:ghp_…»");

    // Depth-capped JSON walker
    let mut deep = Value::String("sk-1234567890abcdefghij".to_string());
    for _ in 0..(REDACT_WALK_MAX_DEPTH + 5) {
        deep = json!({ "n": deep });
    }
    let walked = redactor.redact_json(&deep, RedactMode::Standard);
    let serialized = serde_json::to_string(&walked).unwrap();
    assert!(serialized.contains(REDACT_WALK_DEPTH_MARKER));
}

#[test]
fn test_local_secret_store_parity() {
    let tmp = TempDir::new().unwrap();
    let store = LocalSecretStore::new(tmp.path());

    // Non-agent levels must be refused
    let err = store
        .set("OPENAI_API_KEY", "sk-test-secret", SecretLevel::Owner)
        .unwrap_err();
    assert!(matches!(err, SecretError::LevelRefused(_)));
    assert!(!err.to_string().contains("sk-test-secret"));

    // Agent level CRUD
    store
        .set("OPENAI_API_KEY", "sk-test-1234567890", SecretLevel::Agent)
        .unwrap();
    assert_eq!(
        store
            .get("OPENAI_API_KEY")
            .unwrap()
            .as_deref()
            .map(String::as_str),
        Some("sk-test-1234567890")
    );
    assert_eq!(store.names().unwrap(), vec!["OPENAI_API_KEY".to_string()]);

    // Auth record
    store
        .set_auth(
            "nous",
            json!({"access_token": "tok-123", "expires_at": 999}),
        )
        .unwrap();
    let auth = store.get_auth("nous").unwrap().unwrap();
    assert_eq!(auth["access_token"], "tok-123");

    // Delete
    assert!(store.delete("OPENAI_API_KEY", SecretLevel::Agent).unwrap());
    assert!(!store.delete("OPENAI_API_KEY", SecretLevel::Agent).unwrap());
    assert!(store.get("OPENAI_API_KEY").unwrap().is_none());
}
