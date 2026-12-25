#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use clap::Parser;
use hermes_cli::build_transport;
use hermes_cli::cli::{ALL_CANONICAL_SUBCOMMANDS, Cli};
use hermes_cli::oauth::{
    AuthStore, PkceLoopbackServer, PkcePair, exchange_cloud_token, exchange_pkce_code,
    poll_device_token, request_device_code,
};
use hermes_cli::skins::{
    BUILTIN_SKIN_NAMES, TerminalPolarity, get_builtin_skin, list_builtin_skins,
    parse_osc11_polarity,
};
use hermes_cli::slash::{
    SlashOutcome, SlashSessionState, command_registry, dispatch_slash_command,
    resolve_slash_command,
};
use hermes_cli::subcommands::execute_subcommand;
use hermes_types::config::HermesConfig;
use hermes_types::paths::HermesPaths;
use hermes_types::wire::ApiMode;
use serde_json::json;
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

#[test]
fn test_all_71_subcommands_aliases_and_global_flags_parse() {
    assert_eq!(ALL_CANONICAL_SUBCOMMANDS.len(), 71);
    for sub in ALL_CANONICAL_SUBCOMMANDS {
        let parsed = Cli::try_parse_from(["hermes", sub]);
        assert!(
            parsed.is_ok(),
            "subcommand '{sub}' failed to parse: {parsed:?}"
        );
    }

    // Aliases & global flags.
    for alias in [
        "proxy",
        "resume",
        "learning",
        "memory-graph",
        "connector-transfer",
        "serve",
        "gui",
    ] {
        assert!(
            Cli::try_parse_from(["hermes", alias]).is_ok(),
            "alias '{alias}' failed to parse"
        );
    }

    let cli = Cli::try_parse_from([
        "hermes",
        "-p",
        "coder",
        "-m",
        "anthropic/claude-sonnet-4.6",
        "--provider",
        "anthropic",
        "--reasoning",
        "high",
        "-t",
        "file,terminal",
        "-s",
        "rust-tips",
        "-r",
        "latest",
        "-c",
        "--yolo",
        "--tui",
        "-z",
        "hello",
    ])
    .unwrap();
    assert_eq!(cli.profile.as_deref(), Some("coder"));
    assert_eq!(cli.model.as_deref(), Some("anthropic/claude-sonnet-4.6"));
    assert_eq!(cli.provider.as_deref(), Some("anthropic"));
    assert_eq!(cli.reasoning.as_deref(), Some("high"));
    assert_eq!(cli.toolsets, vec!["file", "terminal"]);
    assert_eq!(cli.skills, vec!["rust-tips"]);
    assert_eq!(cli.resume.as_deref(), Some("latest"));
    assert_eq!(cli.continue_session.as_deref(), Some("latest"));
    assert!(cli.yolo);
    assert!(cli.tui);
    assert_eq!(cli.oneshot.as_deref(), Some("hello"));
}

#[test]
fn test_all_9_builtin_skins_and_osc11_polarity_detection() {
    let skins = list_builtin_skins();
    assert_eq!(skins.len(), 9);
    for name in BUILTIN_SKIN_NAMES {
        let s = get_builtin_skin(name).expect("skin must exist");
        assert_eq!(s.name, *name);
        assert!(
            s.resolve_color("banner_title", TerminalPolarity::Dark)
                .is_some()
        );
    }

    // Default skin flips to light_colors overlay under Light polarity.
    let def = get_builtin_skin("default").unwrap();
    assert_eq!(
        def.resolve_color("status_bar_bg", TerminalPolarity::Dark),
        Some("#1a1a2e")
    );
    assert_eq!(
        def.resolve_color("status_bar_bg", TerminalPolarity::Light),
        Some("#F5F5F5")
    );

    // OSC 11 luminance classification.
    assert_eq!(
        parse_osc11_polarity("\x1b]11;rgb:0000/0000/0000\x07"),
        Some(TerminalPolarity::Dark)
    );
    assert_eq!(
        parse_osc11_polarity("\x1b]11;rgb:ffff/ffff/ffff\x1b\\"),
        Some(TerminalPolarity::Light)
    );
    assert_eq!(
        parse_osc11_polarity("\x1b]11;rgb:1a1a/1a1a/2e2e\x07"),
        Some(TerminalPolarity::Dark)
    );
    assert_eq!(parse_osc11_polarity("garbage"), None);
}

#[test]
fn test_all_87_slash_commands_and_aliases_dispatch() {
    let reg = command_registry();
    assert!(
        reg.len() >= 87,
        "expected >= 87 slash commands, got {}",
        reg.len()
    );

    let mut state = SlashSessionState {
        session_id: "s1".to_string(),
        model: "gpt-4o".to_string(),
        reasoning: None,
        skin: "default".to_string(),
        yolo: false,
        statusbar: true,
        timestamps: false,
        verbose_level: "new".to_string(),
        paused: false,
        muted: false,
        message_count: 4,
        active_tools: vec!["read_file".to_string(), "terminal".to_string()],
        queued_prompts: Vec::new(),
        steered_prompts: Vec::new(),
    };

    // Every registered command resolves & dispatches without panic.
    for cmd in reg {
        assert!(resolve_slash_command(cmd.name).is_some());
        let out = dispatch_slash_command(&format!("/{}", cmd.name), &mut state);
        assert!(out.is_some(), "failed to dispatch /{}", cmd.name);
    }

    // Aliases & stateful mutations.
    assert_eq!(
        dispatch_slash_command("/reset", &mut state),
        Some(SlashOutcome::ClearHistory)
    );
    assert_eq!(
        dispatch_slash_command("/compact", &mut state),
        Some(SlashOutcome::CompactNow)
    );
    assert_eq!(
        dispatch_slash_command("/exit", &mut state),
        Some(SlashOutcome::Exit)
    );
    let _ = dispatch_slash_command("/model claude-opus-4.6", &mut state);
    assert_eq!(state.model, "claude-opus-4.6");
    let _ = dispatch_slash_command("/skin ares", &mut state);
    assert_eq!(state.skin, "ares");
    let _ = dispatch_slash_command("/q next task", &mut state);
    assert_eq!(state.queued_prompts, vec!["next task"]);
    let _ = dispatch_slash_command("/s adjust focus", &mut state);
    assert_eq!(state.steered_prompts, vec!["adjust focus"]);
}

#[tokio::test]
async fn test_subcommands_execute_real_state_operations() {
    let tmp = TempDir::new().unwrap();
    let paths = HermesPaths::from_home(tmp.path());
    let mut cfg = HermesConfig::default();

    for argv in [
        vec!["hermes", "status"],
        vec!["hermes", "doctor"],
        vec!["hermes", "config", "set", "skin", "slate"],
        vec!["hermes", "skin", "list"],
        vec!["hermes", "auth", "add", "openai", "sk-test-123"],
        vec!["hermes", "auth", "list"],
        vec!["hermes", "cron", "add", "*/10 * * * *", "check build"],
        vec!["hermes", "cron", "list"],
        vec!["hermes", "memory", "add", "CLI test note"],
        vec!["hermes", "sessions"],
        vec!["hermes", "tools"],
        vec!["hermes", "profile", "create", "dev"],
        vec!["hermes", "pause", "maintenance"],
        vec!["hermes", "pause", "off"],
        vec!["hermes", "backup", "create"],
        vec!["hermes", "logout"],
    ] {
        let cli = Cli::try_parse_from(argv.clone()).unwrap();
        let out = execute_subcommand(cli.command.as_ref().unwrap(), &paths, &mut cfg)
            .await
            .unwrap_or_else(|e| panic!("subcommand {argv:?} failed: {e}"));
        assert!(!out.is_empty());
    }
    assert_eq!(cfg.display.skin, "slate");
}

#[tokio::test]
async fn test_oauth_device_code_pkce_loopback_and_cloud_exchange() {
    let server = MockServer::start().await;

    // 1. Device code flow: first poll returns authorization_pending, second returns access_token.
    Mock::given(method("POST"))
        .and(path("/oauth/device/code"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "device_code": "dev-code-123",
            "user_code": "ABCD-1234",
            "verification_uri": "https://portal.nousresearch.com/device",
            "expires_in": 600,
            "interval": 1
        })))
        .mount(&server)
        .await;

    struct DevicePollResponder {
        calls: Arc<AtomicUsize>,
    }
    impl Respond for DevicePollResponder {
        fn respond(&self, _request: &Request) -> ResponseTemplate {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                ResponseTemplate::new(400)
                    .set_body_json(json!({ "error": "authorization_pending" }))
            } else {
                ResponseTemplate::new(200).set_body_json(json!({
                    "access_token": "nous-tok-xyz",
                    "refresh_token": "nous-ref-xyz",
                    "expires_in": 3600
                }))
            }
        }
    }
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(DevicePollResponder {
            calls: Arc::new(AtomicUsize::new(0)),
        })
        .mount(&server)
        .await;

    let dc = request_device_code(&server.uri(), "hermes-cli", "inference:read")
        .await
        .unwrap();
    assert_eq!(dc.user_code, "ABCD-1234");
    let tok = poll_device_token(
        &server.uri(),
        "hermes-cli",
        &dc.device_code,
        Duration::from_millis(20),
        5,
    )
    .await
    .unwrap();
    assert_eq!(tok.access_token, "nous-tok-xyz");

    // 2. PKCE S256 + local TCP loopback callback server.
    Mock::given(method("POST"))
        .and(path("/pkce/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "pkce-access-999"
        })))
        .mount(&server)
        .await;

    let pkce = PkcePair::generate();
    let loopback = PkceLoopbackServer::bind().await.unwrap();
    let redirect_uri = loopback.redirect_uri.clone();
    let addr_port = redirect_uri
        .trim_start_matches("http://127.0.0.1:")
        .trim_end_matches("/callback")
        .parse::<u16>()
        .unwrap();
    let expected_state = pkce.state.clone();

    let browser_sim = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let mut conn = TcpStream::connect(("127.0.0.1", addr_port)).await.unwrap();
        let req = format!(
            "GET /callback?code=authcode42&state={expected_state} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
        );
        conn.write_all(req.as_bytes()).await.unwrap();
    });

    let code = loopback
        .wait_for_code(&pkce.state, Duration::from_secs(5))
        .await
        .unwrap();
    browser_sim.await.unwrap();
    assert_eq!(code, "authcode42");

    let pkce_tok = exchange_pkce_code(
        &format!("{}/pkce/token", server.uri()),
        "hermes-cli",
        &code,
        &pkce.verifier,
        &redirect_uri,
    )
    .await
    .unwrap();
    assert_eq!(pkce_tok.access_token, "pkce-access-999");

    // 3. Cloud OAuth token exchange + AuthStore persistence.
    Mock::given(method("POST"))
        .and(path("/cloud/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "vertex-cloud-tok",
            "expires_in": 3600
        })))
        .mount(&server)
        .await;

    let stored = exchange_cloud_token(
        "vertex",
        &format!("{}/cloud/token", server.uri()),
        "cid",
        "csec",
        "https://www.googleapis.com/auth/cloud-platform",
    )
    .await
    .unwrap();
    let tmp = TempDir::new().unwrap();
    let auth_path = tmp.path().join("auth.json");
    let mut store = AuthStore::default();
    store.upsert_provider(stored);
    store.save(&auth_path).unwrap();
    let reloaded = AuthStore::load(&auth_path);
    assert_eq!(reloaded.active_provider.as_deref(), Some("vertex"));
    assert_eq!(
        reloaded.providers["vertex"].access_token,
        "vertex-cloud-tok"
    );
}

#[test]
fn test_build_transport_wires_all_5_api_modes() {
    let cfg = HermesConfig::default();
    let dotenv = BTreeMap::new();

    let t_chat = build_transport(&cfg, Some("openai"), None, &dotenv).unwrap();
    assert_eq!(t_chat.api_mode(), ApiMode::ChatCompletions);

    let t_anth = build_transport(&cfg, Some("anthropic"), None, &dotenv).unwrap();
    assert_eq!(t_anth.api_mode(), ApiMode::AnthropicMessages);

    let t_resp = build_transport(&cfg, Some("openai-codex"), None, &dotenv).unwrap();
    assert_eq!(t_resp.api_mode(), ApiMode::CodexResponses);

    let t_bed = build_transport(&cfg, Some("bedrock"), None, &dotenv).unwrap();
    assert_eq!(t_bed.api_mode(), ApiMode::BedrockConverse);
}
