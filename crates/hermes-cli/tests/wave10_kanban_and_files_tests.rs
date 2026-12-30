#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Wave 10 Integration Tests (`v2.7.0-rs` — Visual Kanban Board & Sandboxed Workspace Files):
//! 1. Kanban Board CRUD + Comments + 100% two-way schema compatibility with `hermes-tools::builtin::kanban`.
//! 2. Sandboxed Workspace Files Explorer (`list`, `read`, `write`, `download`, binary detection)
//!    and fail-closed security guards blocking path traversal (`..`) and sensitive files
//!    (`.env`, `mcp/google/token.json`, `mcp/email/credentials.env`, `private.key`, `.git`).

use std::sync::Arc;

use hermes_dashboard::DashboardState;
use hermes_gateway::platforms::api_server::{ApiServerConfig, ApiServerHandle};
use hermes_gateway::platforms::build_http_client;
use hermes_memory::files::MemoryStore;
use hermes_memory::sqlite::SessionDb;
use hermes_tools::builtin::kanban::{KanbanStore, build_all_kanban_tools};
use hermes_types::config::{BudgetConfig, DatabaseConfig};
use hermes_types::traits::ToolContext;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

async fn start_wave10_dashboard(
    home: &std::path::Path,
    workspace: &std::path::Path,
) -> (ApiServerHandle, String, reqwest::Client) {
    let db = Arc::new(
        SessionDb::open(home.join("state.db"), &DatabaseConfig::default()).expect("open state.db"),
    );
    let mem = MemoryStore::new(home.join("memories"), 2200, 1375);
    let dash = Arc::new(
        DashboardState::new(
            db,
            BudgetConfig::default(),
            Arc::new(Mutex::new(mem)),
            home.join("skills"),
            None,
        )
        .with_home_dir(home.to_path_buf())
        .with_workspace_dir(workspace.to_path_buf()),
    );
    let factory: hermes_gateway::GatewayAgentFactory = Arc::new(|_, _| Err("unused".to_string()));
    let srv = ApiServerHandle::start(
        "127.0.0.1:0",
        ApiServerConfig {
            api_key: Some("wave10-token".to_string()),
            default_model: "anthropic/claude-sonnet-4".to_string(),
            dashboard: Some(dash),
            ..Default::default()
        },
        factory,
    )
    .await
    .expect("start api server");
    let base = srv.base_url();
    let client = build_http_client(&base);
    (srv, base, client)
}

#[tokio::test]
async fn test_wave10_kanban_crud_comments_and_tool_two_way_sync() {
    let tmp = TempDir::new().expect("tempdir");
    let (srv, base, client) = start_wave10_dashboard(tmp.path(), tmp.path()).await;

    // 1. POST /api/dashboard/kanban creates a task
    let created_resp = client
        .post(format!("{base}/api/dashboard/kanban"))
        .bearer_auth("wave10-token")
        .json(&json!({
            "title": "Audit Q4 invoices",
            "description": "Cross-check PDF receipts against ledger",
            "priority": "high",
            "labels": ["finance", "q4"]
        }))
        .send()
        .await
        .expect("post kanban");
    assert_eq!(created_resp.status().as_u16(), 201);
    let created: Value = created_resp.json().await.expect("json");
    let task_id = created["task"]["id"].as_str().expect("task id").to_string();
    assert!(task_id.starts_with("kb_"));

    // 2. PUT /api/dashboard/kanban moves status to `in_progress`
    let moved: Value = client
        .put(format!("{base}/api/dashboard/kanban"))
        .bearer_auth("wave10-token")
        .json(&json!({
            "id": task_id,
            "status": "in_progress"
        }))
        .send()
        .await
        .expect("put kanban")
        .json()
        .await
        .expect("json");
    assert_eq!(moved["task"]["status"], "in_progress");

    // 3. POST /api/dashboard/kanban/comment appends comment
    let cm: Value = client
        .post(format!("{base}/api/dashboard/kanban/comment"))
        .bearer_auth("wave10-token")
        .json(&json!({
            "id": task_id,
            "author": "owner",
            "body": "Prioritize vendor A first."
        }))
        .send()
        .await
        .expect("post comment")
        .json()
        .await
        .expect("json");
    assert_eq!(cm["ok"], true);
    assert_eq!(cm["task"]["comments"].as_array().unwrap().len(), 1);

    // 4. GET /api/dashboard/kanban verifies column counts
    let board: Value = client
        .get(format!("{base}/api/dashboard/kanban"))
        .bearer_auth("wave10-token")
        .send()
        .await
        .expect("get kanban")
        .json()
        .await
        .expect("json");
    assert_eq!(board["counts"]["in_progress"], 1);
    assert_eq!(board["counts"]["total"], 1);

    // 5. Verify 100% compatibility with `hermes-tools::builtin::kanban` (`kanban_list`)!
    let store = Arc::new(KanbanStore::new(tmp.path().join("kanban.json")));
    let tools = build_all_kanban_tools(store);
    let kanban_list = tools
        .into_iter()
        .find(|t| t.name() == "kanban_list")
        .expect("kanban_list tool");
    let ctx = ToolContext {
        session_id: "test".to_string(),
        task_id: "task".to_string(),
        platform: "cli".to_string(),
        cwd: tmp.path().to_path_buf(),
        cancel_token: CancellationToken::new(),
        is_subagent: false,
        is_background_review: false,
    };
    let tool_out = kanban_list
        .execute(json!({ "status": "in_progress" }), &ctx)
        .await
        .expect("kanban_list execute");
    let tool_text = tool_out.content.as_text();
    assert!(
        tool_text.contains("Audit Q4 invoices"),
        "kanban_list did not read task created by Dashboard: {tool_text}"
    );
    assert!(
        tool_text.contains(&task_id),
        "kanban_list missing task_id {task_id}: {tool_text}"
    );

    // 6. DELETE /api/dashboard/kanban removes task
    let del: Value = client
        .delete(format!("{base}/api/dashboard/kanban?id={task_id}"))
        .bearer_auth("wave10-token")
        .send()
        .await
        .expect("delete kanban")
        .json()
        .await
        .expect("json");
    assert_eq!(del["deleted"], true);

    let board_after: Value = client
        .get(format!("{base}/api/dashboard/kanban"))
        .bearer_auth("wave10-token")
        .send()
        .await
        .expect("get kanban after delete")
        .json()
        .await
        .expect("json");
    assert_eq!(board_after["counts"]["total"], 0);

    srv.shutdown();
}

#[tokio::test]
async fn test_wave10_workspace_files_functional_and_fail_closed_security() {
    let outer = TempDir::new().expect("outer tempdir");
    let home = outer.path().join("hermes_home");
    let workspace = outer.path().join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();

    // Secret file OUTSIDE workspace root (for traversal test)
    std::fs::write(outer.path().join("secret.txt"), "TOP_SECRET_OUTSIDE").unwrap();

    // Sensitive files INSIDE workspace that must be blocked (403) and hidden from listing
    std::fs::write(workspace.join(".env"), "OPENAI_API_KEY=sk-secret").unwrap();
    std::fs::write(workspace.join("private.key"), "-----BEGIN PRIVATE KEY-----").unwrap();
    std::fs::create_dir_all(workspace.join(".git")).unwrap();
    std::fs::write(workspace.join(".git").join("config"), "[core]").unwrap();
    std::fs::create_dir_all(workspace.join("mcp").join("google")).unwrap();
    std::fs::write(
        workspace.join("mcp").join("google").join("token.json"),
        r#"{"access_token":"ya29.secret"}"#,
    )
    .unwrap();
    std::fs::create_dir_all(workspace.join("mcp").join("email")).unwrap();
    std::fs::write(
        workspace.join("mcp").join("email").join("credentials.env"),
        "SMTP_PASS=secret",
    )
    .unwrap();

    // Binary file inside workspace
    std::fs::create_dir_all(workspace.join("04-keuangan")).unwrap();
    std::fs::write(
        workspace.join("04-keuangan").join("finance.db"),
        b"SQLite format 3\0\x01\x02binary",
    )
    .unwrap();

    let (srv, base, client) = start_wave10_dashboard(&home, &workspace).await;

    // 1. Write Markdown & CSV files via PUT /api/dashboard/files/write
    let w1 = client
        .put(format!("{base}/api/dashboard/files/write"))
        .bearer_auth("wave10-token")
        .json(&json!({
            "path": "01-riset/laporan.md",
            "content": "# Riset Q4\n\nSemua metrik naik 25%."
        }))
        .send()
        .await
        .expect("write md");
    assert_eq!(w1.status().as_u16(), 200);

    let w2 = client
        .put(format!("{base}/api/dashboard/files/write"))
        .bearer_auth("wave10-token")
        .json(&json!({
            "path": "04-keuangan/rekap.csv",
            "content": "item,amount\nCoffee,25000\nServer,150000\n"
        }))
        .send()
        .await
        .expect("write csv");
    assert_eq!(w2.status().as_u16(), 200);

    // 2. List root directory: sensitive files (.env, private.key, .git) MUST be hidden
    let root_list: Value = client
        .get(format!("{base}/api/dashboard/files"))
        .bearer_auth("wave10-token")
        .send()
        .await
        .expect("list root")
        .json()
        .await
        .expect("json");
    let root_names: Vec<&str> = root_list["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["name"].as_str())
        .collect();
    assert!(root_names.contains(&"01-riset"), "got {root_names:?}");
    assert!(root_names.contains(&"04-keuangan"), "got {root_names:?}");
    assert!(!root_names.contains(&".env"), "LEAKED .env in listing!");
    assert!(!root_names.contains(&"private.key"), "LEAKED private.key!");
    assert!(!root_names.contains(&".git"), "LEAKED .git!");

    // 3. Read Markdown text file & binary .db file
    let read_md: Value = client
        .get(format!(
            "{base}/api/dashboard/files/read?path=01-riset/laporan.md"
        ))
        .bearer_auth("wave10-token")
        .send()
        .await
        .expect("read md")
        .json()
        .await
        .expect("json");
    assert_eq!(read_md["is_binary"], false);
    assert!(
        read_md["content"]
            .as_str()
            .unwrap()
            .contains("Semua metrik naik 25%")
    );

    let read_bin: Value = client
        .get(format!(
            "{base}/api/dashboard/files/read?path=04-keuangan/finance.db"
        ))
        .bearer_auth("wave10-token")
        .send()
        .await
        .expect("read bin")
        .json()
        .await
        .expect("json");
    assert_eq!(read_bin["is_binary"], true);
    assert!(read_bin["content"].is_null());

    // 4. Download CSV file returns Content-Disposition attachment + exact body
    let dl_resp = client
        .get(format!(
            "{base}/api/dashboard/files/download?path=04-keuangan/rekap.csv&token=wave10-token"
        ))
        .send()
        .await
        .expect("download csv");
    assert_eq!(dl_resp.status().as_u16(), 200);
    let disp = dl_resp
        .headers()
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(disp.contains("attachment; filename=\"rekap.csv\""));
    let csv_text = dl_resp.text().await.expect("csv text");
    assert!(csv_text.contains("Coffee,25000"));

    // 5. Security Guards (FAIL-CLOSED HTTP 403)
    for forbidden in [
        "../secret.txt",
        ".env",
        "mcp/google/token.json",
        "mcp/email/credentials.env",
        "private.key",
        ".git/config",
    ] {
        let r_read = client
            .get(format!("{base}/api/dashboard/files/read?path={forbidden}"))
            .bearer_auth("wave10-token")
            .send()
            .await
            .expect("forbidden read");
        assert_eq!(
            r_read.status().as_u16(),
            403,
            "expected HTTP 403 on read '{forbidden}'"
        );

        let r_dl = client
            .get(format!(
                "{base}/api/dashboard/files/download?path={forbidden}"
            ))
            .bearer_auth("wave10-token")
            .send()
            .await
            .expect("forbidden download");
        assert_eq!(
            r_dl.status().as_u16(),
            403,
            "expected HTTP 403 on download '{forbidden}'"
        );

        let r_write = client
            .put(format!("{base}/api/dashboard/files/write"))
            .bearer_auth("wave10-token")
            .json(&json!({ "path": forbidden, "content": "pwned" }))
            .send()
            .await
            .expect("forbidden write");
        assert_eq!(
            r_write.status().as_u16(),
            403,
            "expected HTTP 403 on write '{forbidden}'"
        );
    }

    // 6. Verify SPA HTML includes Wave 10 UI + preserves all 6 existing markers + Wave 10.1 iPad viewport hotfix
    let html = client
        .get(format!("{base}/dashboard"))
        .send()
        .await
        .expect("get dashboard html")
        .text()
        .await
        .expect("html");
    assert!(html.contains("HERMES-RS // Embedded Observatory"));
    assert!(html.contains("Kanban Board"));
    assert!(html.contains("Workspace Files"));
    assert!(html.contains("kanbanBoard"));
    assert!(html.contains("filesBreadcrumb"));
    // Wave 10.1 iPadOS/iOS viewport & composer anti-clipping regression checks
    assert!(html.contains("viewport-fit=cover"));
    assert!(html.contains("100dvh"));
    assert!(html.contains("visualViewport"));
    assert!(html.contains("safe-area-inset-bottom"));
    assert!(
        !html.contains("height: 100vh"),
        "SPA must not use rigid `height: 100vh` (clips composer on iPadOS/iOS Safari)"
    );

    srv.shutdown();
}
