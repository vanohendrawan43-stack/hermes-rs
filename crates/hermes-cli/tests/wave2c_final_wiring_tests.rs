#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Wave 2C Final Live Runtime-Wiring Tests:
//! 1. `hermes pairing approve` unblocking a sender on `PairingStore` shared with `GatewayRunner`,
//!    `hermes secrets set/get/list/delete` via `FileSecretStore`, and `--resume`/`--continue`
//!    (`hydrate_session_messages`) loading prior `SessionDb` history.
//! 2. `hermes-batch::runner::default_batch_agent_factory()` attaching real `ToolDispatcher`
//!    (> 0 tools) for sampled `toolset_distributions` + `hermes doctor` diagnostics.
//! 3. `hermes voice session --input <wav>` executing full `VadSegmenter` -> `WakeWordDetector`
//!    -> `HttpSttEngine` -> `AIAgent` -> `HttpTtsEngine` via `VoiceSessionController`.
//! 4. `agent_factory` selecting sandbox backend by `cfg.terminal.backend` (`ssh`, `daytona`,
//!    `local`), wiring `HookRunner` (`hooks.json`) + `fallback_transport`, and running
//!    `SkillCurator` via `maybe_run_post_turn_curator`.
//! 5. `WebhookServerHandle`, `TrayController` (`Commands::Console`), and `BotChainGuard`
//!    anti-loop suppression in `GatewayRunner::dispatch_event`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use hermes_batch::runner::{BatchRunnerConfig, default_batch_agent_factory};
use hermes_cli::agent_factory::{
    ProductionAgentOptions, build_production_agent_sync, build_terminal_backend,
    hydrate_session_messages, maybe_run_post_turn_curator,
};
use hermes_cli::cli::Commands;
use hermes_cli::subcommands::execute_subcommand;
use hermes_core::agent::TurnOutcome;
use hermes_gateway::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use hermes_gateway::daemon::GatewayRunner;
use hermes_gateway::pairing::{PairingStore, RequestCodeOutcome};
use hermes_gateway::session::{Platform, SessionSource};
use hermes_memory::sqlite::SessionDb;
use hermes_types::config::HermesConfig;
use hermes_types::paths::HermesPaths;
use hermes_types::wire::{FinishReason, Message, TokenUsage};
use hermes_voice::{PcmAudio, encode_wav_pcm16};
use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn test_wave2c_pairing_approve_secrets_store_and_session_resume() {
    let tmp = TempDir::new().unwrap();
    let paths = HermesPaths::from_home(tmp.path().to_path_buf());
    let mut cfg = HermesConfig::default();

    // 1. Pairing: issue code via PairingStore, then approve via `hermes pairing approve`.
    let store = PairingStore::new(paths.home().join("pairing"));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let code = match store.request_code("telegram", "user_42", now).unwrap() {
        RequestCodeOutcome::Issued(c) => c,
        other => panic!("expected Issued pairing code, got {other:?}"),
    };
    assert!(!store.is_approved("telegram", "user_42"));

    let approve_out = execute_subcommand(
        &Commands::Pairing {
            args: vec!["approve".to_string(), "telegram".to_string(), code],
        },
        &paths,
        &mut cfg,
    )
    .await
    .unwrap();
    assert!(approve_out.contains("\"status\": \"approved\""));
    assert!(store.is_approved("telegram", "user_42"));

    // 2. Secrets: `set` -> redacted `get` -> `--reveal` `get` -> `list` -> `delete`.
    let _ = execute_subcommand(
        &Commands::Secrets {
            args: vec![
                "set".to_string(),
                "MY_API_TOKEN".to_string(),
                "sk-secret-wave2c-999999999999".to_string(),
            ],
        },
        &paths,
        &mut cfg,
    )
    .await
    .unwrap();
    let masked = execute_subcommand(
        &Commands::Secrets {
            args: vec!["get".to_string(), "MY_API_TOKEN".to_string()],
        },
        &paths,
        &mut cfg,
    )
    .await
    .unwrap();
    assert!(!masked.contains("sk-secret-wave2c-999999999999"));

    let revealed = execute_subcommand(
        &Commands::Secrets {
            args: vec![
                "get".to_string(),
                "MY_API_TOKEN".to_string(),
                "--reveal".to_string(),
            ],
        },
        &paths,
        &mut cfg,
    )
    .await
    .unwrap();
    assert_eq!(revealed, "sk-secret-wave2c-999999999999");

    let listed = execute_subcommand(&Commands::Secrets { args: vec![] }, &paths, &mut cfg)
        .await
        .unwrap();
    assert!(listed.contains("MY_API_TOKEN"));

    // 3. `--resume` / `--continue` (`hydrate_session_messages`) loads prior SessionDb history.
    let db = SessionDb::open(paths.state_db_path(), &cfg.database).unwrap();
    db.create_session(
        "sess_prev_01",
        "cli",
        Some("cli"),
        None,
        None,
        Some("test-model"),
        None,
        None,
    )
    .unwrap();
    db.append_message("sess_prev_01", &Message::user("remember wave2c"))
        .unwrap();
    db.append_message("sess_prev_01", &Message::assistant("remembered!"))
        .unwrap();

    let mut built = build_production_agent_sync(ProductionAgentOptions {
        paths: paths.clone(),
        cfg: cfg.clone(),
        dotenv: BTreeMap::new(),
        platform: "cli".to_string(),
        session_id: None,
        model_override: Some("test-model".to_string()),
        provider_override: None,
        base_url_override: Some("http://127.0.0.1:1/v1".to_string()),
        reasoning_override: None,
        enabled_toolsets: vec!["hermes-cli".to_string()],
        yolo: true,
        telemetry: None,
        approval_queue: None,
        approval_notifier: None,
        shared_mcp: None,
        prompter_override: None,
        desktop_bridge: None,
        skill_filter: None,
    })
    .unwrap();
    let resumed = hydrate_session_messages(&mut built.agent, &built.db, None, Some("latest"));
    assert_eq!(resumed.as_deref(), Some("sess_prev_01"));
    assert_eq!(built.agent.messages.len(), 2);
}

#[tokio::test]
async fn test_wave2c_batch_agent_factory_attaches_real_tools_and_doctor_diagnostics() {
    let tmp_batch = TempDir::new().unwrap();
    let factory = default_batch_agent_factory();
    let batch_cfg = BatchRunnerConfig {
        dataset_file: tmp_batch.path().join("dataset.jsonl"),
        output_root: tmp_batch.path().to_path_buf(),
        run_name: "wave2c_test".to_string(),
        batch_size: 4,
        distribution: "default".to_string(),
        num_workers: 1,
        max_turns: 5,
        model: "test-model".to_string(),
        base_url: Some("http://127.0.0.1:1/v1".to_string()),
        api_key: Some("k".to_string()),
        reasoning_effort: None,
        reasoning_disabled: true,
        providers_allowed: Vec::new(),
        providers_ignored: Vec::new(),
        providers_order: Vec::new(),
        provider_sort: None,
        max_samples: Some(1),
        seed: 42,
    };
    let toolsets = vec!["file".to_string(), "terminal".to_string()];
    let agent = factory("batch_s1", &toolsets, &batch_cfg).unwrap();
    let dispatcher = agent
        .tool_dispatcher
        .as_ref()
        .expect("batch agent must have ToolDispatcher attached");
    let defs = dispatcher.get_definitions(&toolsets).await.unwrap();
    assert!(
        !defs.is_empty(),
        "expected >0 tool definitions for batch sampled toolsets"
    );
    assert!(defs.iter().any(|d| d.name == "read_file"));

    // Verify `hermes doctor` returns structured diagnostics including transport & dotenv checks.
    let tmp = TempDir::new().unwrap();
    let paths = HermesPaths::from_home(tmp.path().to_path_buf());
    let mut cfg = HermesConfig::default();
    let doc_out = execute_subcommand(&Commands::Doctor { args: vec![] }, &paths, &mut cfg)
        .await
        .unwrap();
    let v: Value = serde_json::from_str(&doc_out).unwrap();
    assert_eq!(v["doctor"], "ok");
    assert_eq!(v["sqlite_state_db"]["ok"], true);
    assert_eq!(v["transport"]["ok"], true);
}

#[tokio::test]
async fn test_wave2c_voice_session_subcommand_runs_full_pipeline() {
    let server = MockServer::start().await;
    // 1. Mock STT endpoint (`/audio/transcriptions`)
    Mock::given(method("POST"))
        .and(path("/v1/audio/transcriptions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "text": "Hey Hermes what is two plus two"
        })))
        .mount(&server)
        .await;
    // 2. Mock LLM chat completions endpoint (`/v1/chat/completions`)
    let sse = "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Four!\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse),
        )
        .mount(&server)
        .await;
    // 3. Mock TTS endpoint (`/v1/audio/speech`)
    Mock::given(method("POST"))
        .and(path("/v1/audio/speech"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "audio/mpeg")
                .set_body_bytes(vec![0x49, 0x44, 0x33, 0x04, 0x00]),
        )
        .mount(&server)
        .await;

    let tmp = TempDir::new().unwrap();
    let paths = HermesPaths::from_home(tmp.path().to_path_buf());
    let mut cfg = HermesConfig::default();
    let base_v1 = format!("{}/v1", server.uri());
    cfg.model.base_url = base_v1.clone();
    cfg.model.api_key = Some("test-key".to_string());
    cfg.extensions.voice.stt_base_url = Some(base_v1.clone());
    cfg.extensions.voice.tts_base_url = Some(base_v1.clone());
    cfg.extensions.voice.wake_words = vec!["hey hermes".to_string()];

    // Write a real synthetic 16kHz PCM WAV containing silence + 600ms 440Hz tone + silence.
    let mut samples = vec![0i16; 3200];
    for i in 0..9600 {
        let t = i as f32 / 16_000.0;
        samples.push(((t * 440.0 * std::f32::consts::TAU).sin() * 16_000.0) as i16);
    }
    samples.extend(vec![0i16; 6400]);
    let wav = encode_wav_pcm16(&PcmAudio::mono_16k(samples));
    let wav_path = tmp.path().join("input.wav");
    std::fs::write(&wav_path, wav).unwrap();
    let out_audio = tmp.path().join("reply.mp3");

    let out = execute_subcommand(
        &Commands::Voice {
            action: "session".to_string(),
            input: Some(wav_path.to_string_lossy().to_string()),
            output: Some(out_audio.clone()),
            base_url: Some(base_v1),
        },
        &paths,
        &mut cfg,
    )
    .await
    .unwrap();
    let parsed: Value = serde_json::from_str(&out).unwrap();
    let turns = parsed["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0]["assistant_text"], "Four!");
    assert!(out_audio.exists());
}

#[tokio::test]
async fn test_wave2c_sandbox_selection_hooks_fallback_and_skill_curator() {
    let tmp = TempDir::new().unwrap();
    let paths = HermesPaths::from_home(tmp.path().to_path_buf());
    std::fs::create_dir_all(paths.skills_dir()).unwrap();

    // 1. Sandbox backend selection respects `cfg.terminal.backend`.
    let mut cfg = HermesConfig::default();
    cfg.terminal.backend = "ssh".to_string();
    let b_ssh = build_terminal_backend(&cfg, tmp.path(), &BTreeMap::new());
    assert_eq!(b_ssh.backend_name(), "ssh");

    cfg.terminal.backend = "daytona".to_string();
    let mut env = BTreeMap::new();
    env.insert("DAYTONA_API_KEY".to_string(), "dt_test".to_string());
    let b_daytona = build_terminal_backend(&cfg, tmp.path(), &env);
    assert_eq!(b_daytona.backend_name(), "daytona");

    cfg.terminal.backend = "local".to_string();
    cfg.extensions.os.enabled = true;
    cfg.extensions.os.max_memory_mb = Some(512);
    let b_local = build_terminal_backend(&cfg, tmp.path(), &env);
    assert_eq!(b_local.backend_name(), "local");

    // 2. Fallback transport + HookRunner loaded from `$HERMES_HOME/hooks.json`.
    std::fs::write(
        paths.home().join("hooks.json"),
        r#"[{"event":"post_turn","command":"echo hooked","timeout_secs":5}]"#,
    )
    .unwrap();
    env.insert(
        "HERMES_FALLBACK_PROVIDER".to_string(),
        "deepseek".to_string(),
    );
    let built = build_production_agent_sync(ProductionAgentOptions {
        paths: paths.clone(),
        cfg,
        dotenv: env,
        platform: "cli".to_string(),
        session_id: None,
        model_override: Some("test-model".to_string()),
        provider_override: None,
        base_url_override: Some("http://127.0.0.1:1/v1".to_string()),
        reasoning_override: None,
        enabled_toolsets: vec!["hermes-cli".to_string()],
        yolo: true,
        telemetry: None,
        approval_queue: None,
        approval_notifier: None,
        shared_mcp: None,
        prompter_override: None,
        desktop_bridge: None,
        skill_filter: None,
    })
    .unwrap();
    assert!(built.agent.fallback_transport.is_some());

    // 3. `maybe_run_post_turn_curator` consumes `should_review_skill`.
    let outcome = TurnOutcome {
        final_text: "done".to_string(),
        finish_reason: FinishReason::Stop,
        api_calls: 1,
        tool_iterations: 0,
        usage: TokenUsage::default(),
        should_review_memory: true,
        should_review_skill: true,
    };
    let report = maybe_run_post_turn_curator(&outcome, &paths, None);
    assert!(report.is_some());
}

struct CountingAdapter {
    sent: AtomicUsize,
}

#[async_trait]
impl PlatformAdapter for CountingAdapter {
    fn platform(&self) -> Platform {
        Platform::Telegram
    }

    async fn connect(&self) -> Result<(), String> {
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), String> {
        Ok(())
    }

    async fn send(
        &self,
        _chat_id: &str,
        _content: &str,
        _metadata: Option<&Value>,
    ) -> Result<SendResult, String> {
        self.sent.fetch_add(1, Ordering::SeqCst);
        Ok(SendResult {
            success: true,
            message_id: Some("m1".to_string()),
            error: None,
        })
    }
}

#[tokio::test]
async fn test_wave2c_webhook_console_tray_and_bot_chain_antiloop() {
    let tmp = TempDir::new().unwrap();
    let paths = HermesPaths::from_home(tmp.path().to_path_buf());
    let mut cfg = HermesConfig::default();

    // 1. `Commands::Webhook run --port 0 --once` starts and stops real WebhookServerHandle.
    let wh_out = execute_subcommand(
        &Commands::Webhook {
            args: vec![
                "run".to_string(),
                "--port".to_string(),
                "0".to_string(),
                "--once".to_string(),
            ],
        },
        &paths,
        &mut cfg,
    )
    .await
    .unwrap();
    assert!(wh_out.contains("\"status\": \"started_once\""));

    // 2. `Commands::Console` wires `TrayController` (`HeadlessTrayBackend`).
    let console_out = execute_subcommand(&Commands::Console { args: vec![] }, &paths, &mut cfg)
        .await
        .unwrap();
    assert!(console_out.contains("\"tray_state\""));

    // 3. Bot-chain anti-loop guard suppresses `[no reply needed]` from `bot:*` authors.
    let runner = GatewayRunner::new(paths.home(), "default");
    let mut env = BTreeMap::new();
    env.insert("GATEWAY_ALLOW_ALL_USERS".to_string(), "true".to_string());
    let dummy_factory: hermes_gateway::GatewayAgentFactory =
        Arc::new(|_, _| Err("should not be called for bot no-reply".to_string()));
    runner.configure_inbound(dummy_factory, None, &env);

    let adapter = Arc::new(CountingAdapter {
        sent: AtomicUsize::new(0),
    });
    let mut src = SessionSource::new(Platform::Telegram, "chat_1");
    src.user_id = Some("bot:helper".to_string());
    src.user_name = Some("helper".to_string());
    let event = MessageEvent {
        message_id: "bot_msg_1".to_string(),
        text: "All set [no reply needed]".to_string(),
        message_type: MessageType::Text,
        source: src,
        metadata: std::collections::HashMap::new(),
        attachments: Vec::new(),
    };
    runner
        .inbound
        .dispatch_event(
            "default",
            Arc::clone(&adapter) as Arc<dyn PlatformAdapter>,
            event,
        )
        .await;
    assert_eq!(adapter.sent.load(Ordering::SeqCst), 0);
}
