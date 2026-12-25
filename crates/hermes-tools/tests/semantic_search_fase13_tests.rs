#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Integration tests for `session_search` hybrid / fts / semantic modes (Fase 13).

use std::sync::Arc;

use hermes_memory::semantic::{LocalHashEmbeddingProvider, SemanticMemoryIndex};
use hermes_memory::sqlite::SessionDb;
use hermes_tools::builtin::session_search::SessionSearchTool;
use hermes_types::config::DatabaseConfig;
use hermes_types::traits::{Tool, ToolContext};
use hermes_types::wire::Message;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn test_session_search_tool_hybrid_fts_semantic_and_fallback() {
    let dir = TempDir::new().expect("tempdir");
    let db = Arc::new(
        SessionDb::open(dir.path().join("state.db"), &DatabaseConfig::default()).expect("open db"),
    );

    db.create_session(
        "s_tool",
        "cli",
        None,
        Some("gpt-4o"),
        None,
        None,
        None,
        None,
    )
    .expect("create session");
    db.append_message(
        "s_tool",
        &Message::user("Rust ownership borrow checker lifetimes and zero cost abstractions"),
    )
    .expect("m1");
    db.append_message(
        "s_tool",
        &Message::assistant("PostgreSQL vacuum analyze query planner B-tree indexes"),
    )
    .expect("m2");

    let index = Arc::new(
        SemanticMemoryIndex::new(
            Arc::clone(&db),
            Arc::new(LocalHashEmbeddingProvider::new(128)),
        )
        .expect("semantic index"),
    );
    let tool =
        SessionSearchTool::new(Arc::clone(&db), None).with_semantic_index(Arc::clone(&index));
    let ctx = ToolContext {
        session_id: "s_tool".to_string(),
        task_id: "t_sem".to_string(),
        platform: "cli".to_string(),
        cwd: dir.path().to_path_buf(),
        cancel_token: CancellationToken::new(),
        is_subagent: false,
        is_background_review: false,
    };

    // 1. Before backfill: default "hybrid" gracefully falls back to FTS5.
    let res_fallback = tool
        .execute(
            json!({ "query": "borrow checker", "session_id": "s_tool" }),
            &ctx,
        )
        .await
        .expect("hybrid fallback");
    assert!(!res_fallback.is_error);
    let parsed_fb: Value = serde_json::from_str(&res_fallback.content.as_text()).expect("json");
    assert_eq!(parsed_fb["mode"], "search");
    assert_eq!(parsed_fb["search_mode"], "fts_fallback");
    assert_eq!(parsed_fb["count"], 1);

    // 2. Backfill embeddings into ext_embeddings.
    let indexed = index.backfill_session("s_tool").await.expect("backfill");
    assert_eq!(indexed, 2);

    // 3. Explicit mode = "hybrid" now uses RRF fusion.
    let res_hybrid = tool
        .execute(
            json!({ "query": "PostgreSQL B-tree", "mode": "hybrid", "session_id": "s_tool" }),
            &ctx,
        )
        .await
        .expect("hybrid search");
    assert!(!res_hybrid.is_error);
    let parsed_hyb: Value = serde_json::from_str(&res_hybrid.content.as_text()).expect("json");
    assert_eq!(parsed_hyb["search_mode"], "hybrid");
    assert!(
        parsed_hyb["results"][0]["snippet"]
            .as_str()
            .unwrap_or_default()
            .contains("PostgreSQL")
    );

    // 4. Explicit mode = "semantic" returns cosine-ranked results.
    let res_sem = tool
        .execute(
            json!({ "query": "Rust lifetimes ownership", "mode": "semantic", "session_id": "s_tool" }),
            &ctx,
        )
        .await
        .expect("semantic search");
    assert!(!res_sem.is_error);
    let parsed_sem: Value = serde_json::from_str(&res_sem.content.as_text()).expect("json");
    assert_eq!(parsed_sem["search_mode"], "semantic");
    assert!(
        parsed_sem["results"][0]["snippet"]
            .as_str()
            .unwrap_or_default()
            .contains("Rust ownership")
    );
    assert!(parsed_sem["results"][0]["cosine"].as_f64().unwrap_or(0.0) > 0.2);

    // 5. Explicit mode = "fts" uses pure FTS5.
    let res_fts = tool
        .execute(
            json!({ "query": "vacuum", "mode": "fts", "session_id": "s_tool" }),
            &ctx,
        )
        .await
        .expect("fts search");
    assert!(!res_fts.is_error);
    let parsed_fts: Value = serde_json::from_str(&res_fts.content.as_text()).expect("json");
    assert_eq!(parsed_fts["search_mode"], "fts");
    assert_eq!(parsed_fts["count"], 1);
}
