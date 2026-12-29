#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Wave 7B Integration Tests:
//! 1. Real Self-Update (`hermes update --check` & full atomic replace against `wiremock` with
//!    `.zip`/`.tar.gz` + `SHA256SUMS.txt` verification, plus fail-closed rejection on bad SHA-256).
//! 2. Smart Model Router with single `OPENAI_BASE_URL` (9Router mock) routing lightweight prompts
//!    to `Fast` tier and complex/architecture prompts to `Frontier` tier while emitting
//!    `router.decision` events to `DashboardTelemetryHub`.
//! 3. `hermes model router` / `hermes router` CLI and `GET/PUT /api/dashboard/router` persistence
//!    to `config.yaml`.

use std::collections::BTreeMap;
use std::sync::Arc;

use flate2::Compression;
use flate2::write::GzEncoder;
use hermes_cli::agent_factory::{ProductionAgentOptions, build_production_agent_sync};
use hermes_cli::cli::{Cli, Commands};
use hermes_cli::subcommands::execute_subcommand;
use hermes_cli::updater::{UpdateOptions, detect_target_triple, run_self_update};
use hermes_dashboard::DashboardState;
use hermes_dashboard::telemetry::{DashboardTelemetryHub, TelemetryEventKind};
use hermes_gateway::platforms::api_server::{ApiServerConfig, ApiServerHandle};
use hermes_gateway::platforms::build_http_client;
use hermes_memory::files::MemoryStore;
use hermes_memory::sqlite::SessionDb;
use hermes_types::config::{BudgetConfig, DatabaseConfig, HermesConfig, RouterTierConfig};
use hermes_types::paths::HermesPaths;
use hermes_types::traits::TelemetrySink;
use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// Build a valid minimal uncompressed (Stored) ZIP archive containing `(filename, bytes)` entries.
fn build_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central_dir = Vec::new();

    for (name, data) in entries {
        let local_offset = out.len() as u32;
        let name_bytes = name.as_bytes();
        let len = data.len() as u32;

        // Local file header (`PK\x03\x04`)
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // method = Stored (0)
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&0u32.to_le_bytes()); // crc32 (unchecked by stored reader)
        out.extend_from_slice(&len.to_le_bytes()); // compressed size
        out.extend_from_slice(&len.to_le_bytes()); // uncompressed size
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory header (`PK\x01\x02`)
        central_dir.extend_from_slice(b"PK\x01\x02");
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // flags
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // method = Stored
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central_dir.extend_from_slice(&0u32.to_le_bytes()); // crc32
        central_dir.extend_from_slice(&len.to_le_bytes()); // comp size
        central_dir.extend_from_slice(&len.to_le_bytes()); // uncomp size
        central_dir.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // extra
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // comment
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central_dir.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central_dir.extend_from_slice(&local_offset.to_le_bytes());
        central_dir.extend_from_slice(name_bytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = central_dir.len() as u32;
    out.extend_from_slice(&central_dir);

    // End of Central Directory (`PK\x05\x06`)
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out
}

fn build_tar_gz(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    {
        let mut tar = tar::Builder::new(&mut gz);
        for (name, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            tar.append_data(&mut header, *name, *data).unwrap();
        }
        tar.finish().unwrap();
    }
    gz.finish().unwrap()
}

#[tokio::test]
async fn test_wave7b_self_update_check_replace_and_fail_closed_sha256() {
    let tmp = TempDir::new().expect("tempdir");
    let install_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&install_dir).unwrap();

    let (target, ext) = detect_target_triple();
    let bin_name = if cfg!(windows) {
        "hermes.exe"
    } else {
        "hermes"
    };
    let existing_bin = install_dir.join(bin_name);
    std::fs::write(&existing_bin, b"OLD_BINARY_V1").unwrap();
    // Ensure user config/env files are never touched
    let env_file = install_dir.join(".env");
    std::fs::write(&env_file, b"OPENAI_API_KEY=keep-me").unwrap();

    let asset_name = format!("hermes-rs-v9.9.9-{target}.{ext}");
    let archive_bytes = if ext == "zip" {
        build_stored_zip(&[(bin_name, b"NEW_BINARY_V9_9_9")])
    } else {
        build_tar_gz(&[(bin_name, b"NEW_BINARY_V9_9_9")])
    };
    let good_sha = hex::encode(Sha256::digest(&archive_bytes));
    let good_sums = format!("{good_sha}  {asset_name}\n");

    let mock = MockServer::start().await;
    let base = mock.uri();

    Mock::given(method("GET"))
        .and(path("/repos/test/hermes-rs/releases/latest"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tag_name": "v9.9.9",
            "assets": [
                {
                    "name": asset_name,
                    "browser_download_url": format!("{base}/download/{asset_name}")
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": format!("{base}/download/SHA256SUMS.txt")
                }
            ]
        })))
        .mount(&mock)
        .await;

    Mock::given(method("GET"))
        .and(path(format!("/download/{asset_name}")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(archive_bytes.clone()))
        .mount(&mock)
        .await;

    Mock::given(method("GET"))
        .and(path("/download/SHA256SUMS.txt"))
        .respond_with(ResponseTemplate::new(200).set_body_string(good_sums))
        .mount(&mock)
        .await;

    // 1. `--check` mode reports update without modifying existing binary
    let check_opts = UpdateOptions {
        check_only: true,
        version: None,
        repo: "test/hermes-rs".to_string(),
        api_base: Some(base.clone()),
        install_dir: Some(install_dir.clone()),
        target_override: None,
    };
    let check_res = run_self_update(&check_opts).await.expect("check update");
    assert_eq!(check_res["latest"], "9.9.9");
    assert_eq!(check_res["update_available"], true);
    assert_eq!(std::fs::read(&existing_bin).unwrap(), b"OLD_BINARY_V1");

    // 2. Full update downloads, verifies SHA-256, and atomically replaces binary
    let apply_opts = UpdateOptions {
        check_only: false,
        ..check_opts.clone()
    };
    let apply_res = run_self_update(&apply_opts).await.expect("apply update");
    assert_eq!(apply_res["updated"], true);
    assert_eq!(apply_res["sha256"], good_sha);
    assert_eq!(std::fs::read(&existing_bin).unwrap(), b"NEW_BINARY_V9_9_9");
    assert_eq!(std::fs::read(&env_file).unwrap(), b"OPENAI_API_KEY=keep-me");

    // 3. Corrupted SHA-256 must fail closed and leave existing binary untouched!
    let bad_mock = MockServer::start().await;
    let bad_base = bad_mock.uri();
    let bad_sums =
        format!("0000000000000000000000000000000000000000000000000000000000000000  {asset_name}\n");
    Mock::given(method("GET"))
        .and(path("/repos/test/hermes-rs/releases/tags/v9.9.10"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tag_name": "v9.9.10",
            "assets": [
                {
                    "name": asset_name,
                    "browser_download_url": format!("{bad_base}/download/{asset_name}")
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": format!("{bad_base}/download/SHA256SUMS.txt")
                }
            ]
        })))
        .mount(&bad_mock)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/download/{asset_name}")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(archive_bytes))
        .mount(&bad_mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/download/SHA256SUMS.txt"))
        .respond_with(ResponseTemplate::new(200).set_body_string(bad_sums))
        .mount(&bad_mock)
        .await;

    let bad_opts = UpdateOptions {
        check_only: false,
        version: Some("v9.9.10".to_string()),
        repo: "test/hermes-rs".to_string(),
        api_base: Some(bad_base),
        install_dir: Some(install_dir.clone()),
        target_override: None,
    };
    let err = run_self_update(&bad_opts)
        .await
        .expect_err("corrupted SHA-256 must fail closed");
    assert!(
        err.contains("SHA-256 checksum mismatch"),
        "expected checksum mismatch error, got: {err}"
    );
    // Existing binary was NOT overwritten
    assert_eq!(std::fs::read(&existing_bin).unwrap(), b"NEW_BINARY_V9_9_9");
}

struct NineRouterResponder {
    seen_models: Arc<Mutex<Vec<String>>>,
}

impl Respond for NineRouterResponder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&req.body).unwrap_or_else(|_| json!({}));
        let model = body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        self.seen_models.lock().push(model.clone());
        let chunk1 = json!({
            "id": "chatcmpl-9r",
            "object": "chat.completion.chunk",
            "choices": [{
                "index": 0,
                "delta": { "role": "assistant", "content": format!("Routed via {model}") },
                "finish_reason": null
            }]
        });
        let chunk2 = json!({
            "id": "chatcmpl-9r",
            "object": "chat.completion.chunk",
            "choices": [{
                "index": 0,
                "delta": {},
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 12, "completion_tokens": 6, "total_tokens": 18 }
        });
        let sse = format!("data: {chunk1}\n\ndata: {chunk2}\n\ndata: [DONE]\n\n");
        ResponseTemplate::new(200)
            .insert_header("content-type", "text/event-stream")
            .set_body_string(sse)
    }
}

#[tokio::test]
async fn test_wave7b_smart_router_9router_single_endpoint_and_telemetry() {
    let tmp = TempDir::new().expect("tempdir");
    let paths = HermesPaths::from_home(tmp.path());
    let mock_9r = MockServer::start().await;
    let seen_models = Arc::new(Mutex::new(Vec::<String>::new()));

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(NineRouterResponder {
            seen_models: Arc::clone(&seen_models),
        })
        .mount(&mock_9r)
        .await;

    let mut cfg = HermesConfig::default();
    cfg.extensions.router.enabled = true;
    cfg.extensions.router.fast = Some(RouterTierConfig {
        model: "Dmt/deepseek-v4-1-flash-1214-unrestricted".to_string(),
        provider: None,
        max_context_chars: None,
    });
    cfg.extensions.router.balanced = Some(RouterTierConfig {
        model: "Dmt/qwen-3-coder".to_string(),
        provider: None,
        max_context_chars: None,
    });
    cfg.extensions.router.frontier = Some(RouterTierConfig {
        model: "Dmt/claude/sonnet-5-6".to_string(),
        provider: None,
        max_context_chars: None,
    });

    let mut dotenv = BTreeMap::new();
    dotenv.insert(
        "OPENAI_BASE_URL".to_string(),
        format!("{}/v1", mock_9r.uri()),
    );
    dotenv.insert(
        "OPENAI_API_KEY".to_string(),
        "sk-9router-single-key".to_string(),
    );

    let hub = Arc::new(DashboardTelemetryHub::default());
    let sink: Arc<dyn TelemetrySink> = Arc::clone(&hub) as Arc<dyn TelemetrySink>;

    let mut built = build_production_agent_sync(ProductionAgentOptions {
        paths,
        cfg,
        dotenv,
        platform: "cli".to_string(),
        session_id: Some("sess_9router_test".to_string()),
        model_override: None,
        provider_override: None,
        base_url_override: None,
        reasoning_override: None,
        enabled_toolsets: Vec::new(),
        yolo: true,
        telemetry: Some(sink),
        approval_queue: None,
        approval_notifier: None,
        shared_mcp: None,
        prompter_override: None,
        desktop_bridge: None,
        skill_filter: None,
    })
    .expect("build production agent with 9router");

    // 1. Lightweight prompt -> Fast tier
    let out1 = built
        .agent
        .run_conversation("Halo, apa kabar hari ini?")
        .await
        .expect("turn 1");
    assert!(
        out1.final_text
            .contains("Dmt/deepseek-v4-1-flash-1214-unrestricted")
    );

    // 2. Complex architecture/security prompt -> Frontier tier
    let out2 = built
        .agent
        .run_conversation(
            "Please perform a security audit and root cause analysis of this deadlock",
        )
        .await
        .expect("turn 2");
    assert!(out2.final_text.contains("Dmt/claude/sonnet-5-6"));

    let models = seen_models.lock().clone();
    assert_eq!(
        models,
        vec![
            "Dmt/deepseek-v4-1-flash-1214-unrestricted".to_string(),
            "Dmt/claude/sonnet-5-6".to_string(),
        ]
    );

    // 3. Verify `router.decision` telemetry events reached DashboardTelemetryHub
    let events = hub.recent_events();
    let router_events: Vec<String> = events
        .iter()
        .filter(|e| {
            e.kind == TelemetryEventKind::RouterDecision
                && e.payload["raw_kind"].as_str() == Some("router.decision")
        })
        .map(|e| e.payload["detail"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(
        router_events
            .iter()
            .any(|d| d.contains("tier=Fast")
                && d.contains("Dmt/deepseek-v4-1-flash-1214-unrestricted")),
        "expected Fast router.decision telemetry, got {router_events:?}"
    );
    assert!(
        router_events
            .iter()
            .any(|d| d.contains("tier=Frontier") && d.contains("Dmt/claude/sonnet-5-6")),
        "expected Frontier router.decision telemetry, got {router_events:?}"
    );
}

#[tokio::test]
async fn test_wave7b_router_cli_and_dashboard_api_persistence() {
    let tmp = TempDir::new().expect("tempdir");
    let paths = HermesPaths::from_home(tmp.path());
    let mut cfg = HermesConfig::default();
    cfg.save_to_path(&paths.config_path()).unwrap();

    // 1. CLI `hermes model router enable` & `set-tier`
    let cli_enable = <Cli as clap::Parser>::parse_from(["hermes", "model", "router", "enable"]);
    execute_subcommand(cli_enable.command.as_ref().unwrap(), &paths, &mut cfg)
        .await
        .expect("enable router");

    let cli_fast = <Cli as clap::Parser>::parse_from([
        "hermes",
        "model",
        "router",
        "set-tier",
        "fast",
        "Dmt/deepseek-v4-1-flash",
    ]);
    execute_subcommand(cli_fast.command.as_ref().unwrap(), &paths, &mut cfg)
        .await
        .expect("set fast tier");

    // Top-level `hermes router set-tier frontier ...`
    let cli_frontier = <Cli as clap::Parser>::parse_from([
        "hermes",
        "router",
        "set-tier",
        "frontier",
        "Dmt/claude/sonnet-5-6",
    ]);
    assert!(matches!(
        cli_frontier.command,
        Some(Commands::Router { .. })
    ));
    execute_subcommand(cli_frontier.command.as_ref().unwrap(), &paths, &mut cfg)
        .await
        .expect("set frontier tier");

    let reloaded = HermesConfig::load(&paths).expect("reload config.yaml");
    assert!(reloaded.extensions.router.enabled);
    assert_eq!(
        reloaded.extensions.router.fast.as_ref().unwrap().model,
        "Dmt/deepseek-v4-1-flash"
    );
    assert_eq!(
        reloaded.extensions.router.frontier.as_ref().unwrap().model,
        "Dmt/claude/sonnet-5-6"
    );

    // 2. Dashboard `GET/PUT /api/dashboard/router`
    let db = Arc::new(
        SessionDb::open(paths.state_db_path(), &DatabaseConfig::default()).expect("open db"),
    );
    let mem = MemoryStore::new(paths.memories_dir(), 2200, 1375);
    let dash = Arc::new(
        DashboardState::new(
            db,
            BudgetConfig::default(),
            Arc::new(Mutex::new(mem)),
            paths.skills_dir(),
            None,
        )
        .with_home_dir(tmp.path().to_path_buf()),
    );
    let factory: hermes_gateway::GatewayAgentFactory = Arc::new(|_, _| Err("unused".to_string()));
    let srv = ApiServerHandle::start(
        "127.0.0.1:0",
        ApiServerConfig {
            dashboard: Some(dash),
            ..Default::default()
        },
        factory,
    )
    .await
    .expect("start api server");
    let base = srv.base_url();
    let client = build_http_client(&base);

    let got: Value = client
        .get(format!("{base}/api/dashboard/router"))
        .send()
        .await
        .expect("get router")
        .json()
        .await
        .expect("json");
    assert_eq!(got["router"]["enabled"], true);
    assert_eq!(got["router"]["fast"]["model"], "Dmt/deepseek-v4-1-flash");

    let put_resp: Value = client
        .put(format!("{base}/api/dashboard/router"))
        .json(&json!({
            "enabled": true,
            "fast_model": "Dmt/fast-v2",
            "balanced_model": "Dmt/balanced-v2",
            "frontier_model": "Dmt/frontier-v2"
        }))
        .send()
        .await
        .expect("put router")
        .json()
        .await
        .expect("json");
    assert_eq!(put_resp["ok"], true);
    assert_eq!(put_resp["router"]["balanced"]["model"], "Dmt/balanced-v2");

    let final_cfg = HermesConfig::load(&paths).expect("reload config after PUT");
    assert_eq!(
        final_cfg.extensions.router.fast.as_ref().unwrap().model,
        "Dmt/fast-v2"
    );
    assert_eq!(
        final_cfg.extensions.router.balanced.as_ref().unwrap().model,
        "Dmt/balanced-v2"
    );
    assert_eq!(
        final_cfg.extensions.router.frontier.as_ref().unwrap().model,
        "Dmt/frontier-v2"
    );

    srv.shutdown();
}
