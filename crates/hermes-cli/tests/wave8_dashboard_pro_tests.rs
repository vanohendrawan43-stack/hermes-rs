#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Wave 8 Integration Tests (`v2.6.0-rs` — Embedded Dashboard Pro):
//! 1. MCP Servers Manager CRUD (`GET/PUT/DELETE /api/dashboard/mcp`, `POST /api/dashboard/mcp/test`),
//!    verifying zero plaintext secret leakage and masked secret preservation on re-PUT.
//! 2. Safe Settings & `.env` Editor (`GET/PUT /api/dashboard/settings`), verifying masked `.env`
//!    previews, budget limit persistence to `config.yaml`, and comment/line-preserving `.env` updates.
//! 3. 14-day `daily_series` aggregation in `GET /api/dashboard/budget` from `ext_budget_ledger`.
//! 4. One-Click Full Backup (`GET /api/dashboard/backup`) `.tar.gz` archive containing config/memory/
//!    skills/state.db while strictly excluding `.env`, `auth.json`, and `.vault_key`.
//! 5. System Health Overview (`GET /api/dashboard/system`) & SPA HTML checks.

use std::sync::Arc;

use async_trait::async_trait;
use flate2::read::GzDecoder;
use hermes_dashboard::DashboardState;
use hermes_dashboard::pro::McpConnectionTester;
use hermes_gateway::daemon::GatewayRunner;
use hermes_gateway::platforms::api_server::{ApiServerConfig, ApiServerHandle};
use hermes_gateway::platforms::build_http_client;
use hermes_memory::budget::BudgetGuard;
use hermes_memory::files::MemoryStore;
use hermes_memory::sqlite::SessionDb;
use hermes_types::config::{BudgetConfig, DatabaseConfig, HermesConfig, McpServerConfig};
use hermes_types::paths::HermesPaths;
use hermes_types::traits::BudgetChecker;
use hermes_types::wire::TokenUsage;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tempfile::TempDir;

struct MockMcpTester;

#[async_trait]
impl McpConnectionTester for MockMcpTester {
    async fn test_server(&self, name: &str, _cfg: &McpServerConfig) -> Result<Vec<String>, String> {
        Ok(vec![format!("{name}__ping"), format!("{name}__search")])
    }
}

async fn start_pro_dashboard(
    home: &std::path::Path,
) -> (Arc<SessionDb>, ApiServerHandle, String, reqwest::Client) {
    let db = Arc::new(
        SessionDb::open(home.join("state.db"), &DatabaseConfig::default()).expect("open state.db"),
    );
    let mem = MemoryStore::new(home.join("memories"), 2200, 1375);
    let dash = Arc::new(
        DashboardState::new(
            Arc::clone(&db),
            BudgetConfig::default(),
            Arc::new(Mutex::new(mem)),
            home.join("skills"),
            None,
        )
        .with_home_dir(home.to_path_buf())
        .with_mcp_tester(Arc::new(MockMcpTester)),
    );
    let gw = Arc::new(GatewayRunner::new(home, "default"));
    let factory: hermes_gateway::GatewayAgentFactory = Arc::new(|_, _| Err("unused".to_string()));
    let srv = ApiServerHandle::start(
        "127.0.0.1:0",
        ApiServerConfig {
            api_key: Some("wave8-token".to_string()),
            default_model: "anthropic/claude-sonnet-4".to_string(),
            dashboard: Some(dash),
            gateway: Some(gw),
            ..Default::default()
        },
        factory,
    )
    .await
    .expect("start api server");
    let base = srv.base_url();
    let client = build_http_client(&base);
    (db, srv, base, client)
}

#[tokio::test]
async fn test_wave8_mcp_crud_secret_masking_preservation_and_live_test() {
    let tmp = TempDir::new().expect("tempdir");
    let paths = HermesPaths::from_home(tmp.path());
    let (_db, srv, base, client) = start_pro_dashboard(tmp.path()).await;

    // 1. PUT creates MCP server with secret bearer_token & env
    let put1: Value = client
        .put(format!("{base}/api/dashboard/mcp"))
        .bearer_auth("wave8-token")
        .json(&json!({
            "name": "my-http-mcp",
            "enabled": true,
            "transport": "http",
            "url": "http://127.0.0.1:9999/mcp",
            "bearer_token": "sk-mcp-super-secret-9999",
            "env": { "MCP_API_SECRET": "top-secret-env-val" },
            "deferred": true
        }))
        .send()
        .await
        .expect("put mcp")
        .json()
        .await
        .expect("json");
    assert_eq!(put1["ok"], true);
    assert_eq!(put1["server"]["has_bearer_token"], true);

    // 2. GET must NEVER leak plaintext bearer_token or env value
    let get_text = client
        .get(format!("{base}/api/dashboard/mcp"))
        .bearer_auth("wave8-token")
        .send()
        .await
        .expect("get mcp")
        .text()
        .await
        .expect("text");
    assert!(
        !get_text.contains("sk-mcp-super-secret-9999"),
        "bearer_token leaked in GET /api/dashboard/mcp!"
    );
    assert!(
        !get_text.contains("top-secret-env-val"),
        "env secret leaked in GET /api/dashboard/mcp!"
    );
    let get_json: Value = serde_json::from_str(&get_text).expect("json");
    assert_eq!(get_json["servers"][0]["has_bearer_token"], true);
    assert_eq!(get_json["servers"][0]["bearer_token_masked"], "***");
    assert_eq!(get_json["servers"][0]["env_keys"][0], "MCP_API_SECRET");

    // 3. Re-PUT with masked placeholders MUST preserve original secrets on disk
    let put2: Value = client
        .put(format!("{base}/api/dashboard/mcp"))
        .bearer_auth("wave8-token")
        .json(&json!({
            "name": "my-http-mcp",
            "enabled": false,
            "transport": "http",
            "url": "http://127.0.0.1:9999/mcp",
            "bearer_token": "***",
            "env": { "MCP_API_SECRET": "***" }
        }))
        .send()
        .await
        .expect("re-put mcp")
        .json()
        .await
        .expect("json");
    assert_eq!(put2["ok"], true);

    let cfg = HermesConfig::load(&paths).expect("load config");
    let saved = cfg.mcp_servers.get("my-http-mcp").expect("saved mcp");
    assert!(!saved.enabled);
    assert_eq!(
        saved.bearer_token.as_deref(),
        Some("sk-mcp-super-secret-9999")
    );
    assert_eq!(
        saved.env.get("MCP_API_SECRET").map(String::as_str),
        Some("top-secret-env-val")
    );

    // 4. POST /api/dashboard/mcp/test invokes live tester
    let test_res: Value = client
        .post(format!("{base}/api/dashboard/mcp/test"))
        .bearer_auth("wave8-token")
        .json(&json!({ "name": "my-http-mcp" }))
        .send()
        .await
        .expect("test mcp")
        .json()
        .await
        .expect("json");
    assert_eq!(test_res["ok"], true);
    assert_eq!(test_res["tools_count"], 2);

    // 5. DELETE removes server from config.yaml
    let del_res: Value = client
        .delete(format!("{base}/api/dashboard/mcp?name=my-http-mcp"))
        .bearer_auth("wave8-token")
        .send()
        .await
        .expect("delete mcp")
        .json()
        .await
        .expect("json");
    assert_eq!(del_res["deleted"], true);
    let cfg_after = HermesConfig::load(&paths).expect("reload config");
    assert!(!cfg_after.mcp_servers.contains_key("my-http-mcp"));

    srv.shutdown();
}

#[tokio::test]
async fn test_wave8_settings_and_dotenv_editor_masking_and_preservation() {
    let tmp = TempDir::new().expect("tempdir");
    let paths = HermesPaths::from_home(tmp.path());
    std::fs::write(
        paths.env_path(),
        "# Keep this comment\nEXISTING_KEY=supersecretvalue1234\nOTHER_KEY=anothersecret9876\n",
    )
    .unwrap();

    let (_db, srv, base, client) = start_pro_dashboard(tmp.path()).await;

    // 1. GET /api/dashboard/settings masks all .env values
    let raw_get = client
        .get(format!("{base}/api/dashboard/settings"))
        .bearer_auth("wave8-token")
        .send()
        .await
        .expect("get settings")
        .text()
        .await
        .expect("text");
    assert!(
        !raw_get.contains("supersecretvalue1234"),
        "plaintext .env value leaked!"
    );
    assert!(
        !raw_get.contains("anothersecret9876"),
        "plaintext .env value leaked!"
    );
    let got: Value = serde_json::from_str(&raw_get).expect("json");
    let entries = got["env_entries"].as_array().expect("env_entries");
    assert!(
        entries
            .iter()
            .any(|e| e["key"] == "EXISTING_KEY" && e["masked_preview"] == "supe...1234")
    );

    // 2. PUT /api/dashboard/settings updates budget limits + adds a new .env key without breaking old keys
    let put_res: Value = client
        .put(format!("{base}/api/dashboard/settings"))
        .bearer_auth("wave8-token")
        .json(&json!({
            "settings": {
                "delegation_max_spawn_depth": 3,
                "semantic_enabled": true,
                "budget": {
                    "enabled": true,
                    "daily_limit_usd": 12.5,
                    "monthly_limit_usd": 200.0
                }
            },
            "env_updates": [
                { "key": "NEW_API_KEY", "value": "freshsecret5555" }
            ]
        }))
        .send()
        .await
        .expect("put settings")
        .json()
        .await
        .expect("json");
    assert_eq!(put_res["ok"], true);
    assert_eq!(put_res["settings"]["budget"]["daily_limit_usd"], 12.5);

    let cfg = HermesConfig::load(&paths).expect("load config");
    assert_eq!(cfg.delegation.max_spawn_depth, 3);
    assert!(cfg.extensions.semantic.enabled);
    assert!(cfg.extensions.budget.enabled);
    assert_eq!(cfg.extensions.budget.daily_limit_usd, Some(12.5));

    let env_after = std::fs::read_to_string(paths.env_path()).unwrap();
    assert!(!env_after.starts_with('\u{FEFF}'), ".env must not have BOM");
    assert!(env_after.contains("# Keep this comment"));
    assert!(env_after.contains("EXISTING_KEY=supersecretvalue1234"));
    assert!(env_after.contains("OTHER_KEY=anothersecret9876"));
    assert!(env_after.contains("NEW_API_KEY=freshsecret5555"));

    srv.shutdown();
}

#[tokio::test]
async fn test_wave8_budget_14_day_daily_series() {
    let tmp = TempDir::new().expect("tempdir");
    let (db, srv, base, client) = start_pro_dashboard(tmp.path()).await;

    let guard = BudgetGuard::new(Arc::clone(&db), BudgetConfig::default()).expect("budget guard");
    let usage = TokenUsage {
        input_tokens: 100_000,
        output_tokens: 20_000,
        ..Default::default()
    };
    guard
        .record_usage("sess_1", "default", "anthropic/claude-sonnet-4", &usage)
        .expect("record 1");
    guard
        .record_usage("sess_2", "default", "deepseek/deepseek-chat", &usage)
        .expect("record 2");

    let budget: Value = client
        .get(format!("{base}/api/dashboard/budget"))
        .bearer_auth("wave8-token")
        .send()
        .await
        .expect("get budget")
        .json()
        .await
        .expect("json");
    let series = budget["daily_series"]
        .as_array()
        .expect("daily_series array");
    assert_eq!(series.len(), 14, "expected exactly 14 daily buckets");
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let today_pt = series
        .iter()
        .find(|p| p["date"].as_str() == Some(today.as_str()))
        .expect("today bucket present");
    assert_eq!(today_pt["calls"].as_i64(), Some(2));
    assert!(today_pt["cost_usd"].as_f64().unwrap_or(0.0) > 0.0);

    srv.shutdown();
}

#[tokio::test]
async fn test_wave8_backup_tar_gz_excludes_secrets_and_system_health_works() {
    let tmp = TempDir::new().expect("tempdir");
    let paths = HermesPaths::from_home(tmp.path());

    // Populate legitimate state files
    let cfg = HermesConfig::default();
    cfg.save_to_path(&paths.config_path()).unwrap();
    std::fs::write(paths.soul_md_path(), "Be concise and helpful.").unwrap();
    std::fs::create_dir_all(paths.memories_dir()).unwrap();
    std::fs::write(paths.memory_md_path(), "Fact 1").unwrap();
    std::fs::create_dir_all(paths.skills_dir().join("demo")).unwrap();
    std::fs::write(
        paths.skills_dir().join("demo").join("SKILL.md"),
        "---\nname: demo\ndescription: Demo skill\n---\nHello",
    )
    .unwrap();

    // Populate sensitive files that MUST BE EXCLUDED from backup
    std::fs::write(paths.env_path(), "OPENAI_API_KEY=sk-never-backup-me").unwrap();
    std::fs::write(paths.auth_path(), r#"{"token":"secret-oauth"}"#).unwrap();
    std::fs::write(tmp.path().join(".vault_key"), "deadbeefvaultkey").unwrap();

    let (_db, srv, base, client) = start_pro_dashboard(tmp.path()).await;

    // 1. Download backup tar.gz via `?token=`
    let resp = client
        .get(format!("{base}/api/dashboard/backup?token=wave8-token"))
        .send()
        .await
        .expect("get backup");
    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("application/gzip")
    );
    let disp = resp
        .headers()
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(disp.contains("attachment; filename=\"hermes-backup-default-"));

    let gz_bytes = resp.bytes().await.expect("backup bytes");
    let gz = GzDecoder::new(gz_bytes.as_ref());
    let mut tar = tar::Archive::new(gz);
    let mut names = Vec::new();
    for entry in tar.entries().expect("tar entries") {
        let e = entry.expect("entry");
        names.push(e.path().unwrap().to_string_lossy().replace('\\', "/"));
    }
    assert!(names.contains(&"config.yaml".to_string()), "got {names:?}");
    assert!(names.contains(&"SOUL.md".to_string()), "got {names:?}");
    assert!(
        names.contains(&"memories/MEMORY.md".to_string()),
        "got {names:?}"
    );
    assert!(
        names.contains(&"skills/demo/SKILL.md".to_string()),
        "got {names:?}"
    );
    assert!(names.contains(&"state.db".to_string()), "got {names:?}");
    assert!(!names.iter().any(|n| n.ends_with(".env")), "LEAKED .env!");
    assert!(
        !names.iter().any(|n| n.ends_with("auth.json")),
        "LEAKED auth.json!"
    );
    assert!(
        !names.iter().any(|n| n.ends_with(".vault_key")),
        "LEAKED .vault_key!"
    );

    // 2. GET /api/dashboard/system returns valid system health
    let sys: Value = client
        .get(format!("{base}/api/dashboard/system"))
        .bearer_auth("wave8-token")
        .send()
        .await
        .expect("get system")
        .json()
        .await
        .expect("json");
    assert_eq!(sys["version"], env!("CARGO_PKG_VERSION"));
    assert!(sys["uptime_secs"].is_u64());
    assert!(sys["active_adapters"].is_array());
    assert_eq!(sys["profiles_count"], 1);

    // 3. GET /dashboard HTML retains Fase 11 header and includes Wave 8 Pro UI tabs
    let html = client
        .get(format!("{base}/dashboard"))
        .send()
        .await
        .expect("get html")
        .text()
        .await
        .expect("html text");
    assert!(html.contains("HERMES-RS // Embedded Observatory"));
    assert!(html.contains("MCP Servers"));
    assert!(html.contains("Settings &amp; Safe .env Editor"));
    assert!(html.contains("dailySvgChart"));
    assert!(html.contains("healthStrip"));

    srv.shutdown();
}
