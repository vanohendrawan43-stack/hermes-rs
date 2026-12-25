#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Integration & unit tests for Fase 13 — Hybrid Semantic Memory (FTS5 + Vector Cosine + RRF).

use std::sync::Arc;

use hermes_memory::semantic::{
    DEFAULT_RRF_ALPHA, DEFAULT_RRF_K, EmbeddingProvider, LocalHashEmbeddingProvider,
    OpenAiCompatEmbeddingProvider, SemanticMemoryIndex, SemanticSearchHit, cosine_similarity,
    decode_vector_f32_le, encode_vector_f32_le, l2_normalize, rrf_fuse,
};
use hermes_memory::sqlite::{SearchHit, SessionDb};
use hermes_types::config::{DatabaseConfig, HermesConfig, SemanticMemoryConfig};
use hermes_types::wire::Message;
use tempfile::TempDir;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[test]
fn test_f32_le_roundtrip_and_cosine_similarity() {
    let original = vec![0.25_f32, -1.5, 3.75, 0.0, 42.125];
    let bytes = encode_vector_f32_le(&original);
    assert_eq!(bytes.len(), original.len() * 4);
    let decoded = decode_vector_f32_le(&bytes).expect("decode valid f32 LE");
    assert_eq!(decoded, original);

    // Reject malformed byte length
    assert!(decode_vector_f32_le(&[1, 2, 3]).is_err());

    // Cosine similarity identities
    let mut v1 = vec![3.0_f32, 4.0, 0.0];
    l2_normalize(&mut v1);
    assert!((v1[0] - 0.6).abs() < 1e-5);
    assert!((v1[1] - 0.8).abs() < 1e-5);

    assert!((cosine_similarity(&[1.0, 2.0, 3.0], &[2.0, 4.0, 6.0]) - 1.0).abs() < 1e-5);
    assert!(cosine_similarity(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-5);
    assert!((cosine_similarity(&[1.0, 0.0], &[-1.0, 0.0]) + 1.0).abs() < 1e-5);
    assert_eq!(cosine_similarity(&[0.0, 0.0], &[1.0, 2.0]), 0.0);
    assert_eq!(cosine_similarity(&[1.0], &[1.0, 2.0]), 0.0);
}

#[test]
fn test_rrf_fusion_boosts_joint_semantic_and_keyword_match() {
    // Doc 2 is rank #2 in semantic AND rank #2 in FTS5.
    // Doc 1 is rank #1 in semantic only; Doc 3 is rank #1 in FTS5 only.
    // Under RRF (k=60, alpha=0.5), Doc 2 scores 0.5/62 + 0.5/62 = 1/62 > 0.5/61, so Doc 2 wins #1!
    let semantic_hits = vec![
        SemanticSearchHit {
            message_id: 1,
            session_id: "s1".to_string(),
            role: "user".to_string(),
            content: "semantic only".to_string(),
            timestamp: 1.0,
            score: 0.95,
            semantic_rank: Some(1),
            fts_rank: None,
            cosine: Some(0.95),
        },
        SemanticSearchHit {
            message_id: 2,
            session_id: "s1".to_string(),
            role: "user".to_string(),
            content: "both semantic and keyword".to_string(),
            timestamp: 2.0,
            score: 0.88,
            semantic_rank: Some(2),
            fts_rank: None,
            cosine: Some(0.88),
        },
    ];
    let fts_hits = vec![
        SearchHit {
            message_id: 3,
            session_id: "s1".to_string(),
            role: "user".to_string(),
            content: "keyword only".to_string(),
            tool_name: None,
            timestamp: 3.0,
            rank: -1.0,
        },
        SearchHit {
            message_id: 2,
            session_id: "s1".to_string(),
            role: "user".to_string(),
            content: "both semantic and keyword".to_string(),
            tool_name: None,
            timestamp: 2.0,
            rank: -2.0,
        },
    ];

    let fused = rrf_fuse(
        &semantic_hits,
        &fts_hits,
        DEFAULT_RRF_ALPHA,
        DEFAULT_RRF_K,
        5,
    );
    assert_eq!(fused.len(), 3);
    assert_eq!(fused[0].message_id, 2);
    assert_eq!(fused[0].semantic_rank, Some(2));
    assert_eq!(fused[0].fts_rank, Some(2));
    let expected = 0.5 * (1.0 / 62.0) + 0.5 * (1.0 / 62.0);
    assert!((fused[0].score - expected).abs() < 1e-9);
}

#[tokio::test]
async fn test_backfill_hybrid_search_and_v35_schema_preserved() {
    let dir = TempDir::new().expect("tempdir");
    let db = Arc::new(
        SessionDb::open(dir.path().join("state.db"), &DatabaseConfig::default()).expect("open db"),
    );

    db.create_session(
        "sess_sem",
        "cli",
        None,
        Some("claude-sonnet-4-5"),
        None,
        None,
        None,
        None,
    )
    .expect("create session");
    db.append_message(
        "sess_sem",
        &Message::user("Rust async runtime with tokio channels and cancellation tokens"),
    )
    .expect("append m1");
    db.append_message(
        "sess_sem",
        &Message::assistant("SQLite FTS5 trigram indexing for fast full text queries"),
    )
    .expect("append m2");
    db.append_message(
        "sess_sem",
        &Message::user("Deploy Kubernetes pods with ingress TLS certificates"),
    )
    .expect("append m3");

    let provider = Arc::new(LocalHashEmbeddingProvider::new(128));
    let index = SemanticMemoryIndex::new(Arc::clone(&db), provider).expect("init semantic index");

    assert!(
        !index
            .has_embeddings(Some("sess_sem"))
            .expect("has_embeddings")
    );

    // Backfill all 3 messages; second backfill should be idempotent (0 new).
    let count1 = index
        .backfill_session("sess_sem")
        .await
        .expect("backfill 1");
    assert_eq!(count1, 3);
    let count2 = index
        .backfill_session("sess_sem")
        .await
        .expect("backfill 2");
    assert_eq!(count2, 0);
    assert!(
        index
            .has_embeddings(Some("sess_sem"))
            .expect("has_embeddings after")
    );

    // Semantic search finds the tokio/Rust message at #1
    let sem_hits = index
        .search_semantic("tokio async cancellation", Some("sess_sem"), 3)
        .await
        .expect("semantic search");
    assert!(!sem_hits.is_empty());
    assert!(sem_hits[0].content.contains("tokio"));
    assert!(sem_hits[0].cosine.unwrap_or(0.0) > 0.2);

    // Hybrid search fuses FTS5 + vector cosine cleanly
    let hybrid_hits = index
        .search_hybrid("SQLite FTS5 trigram", Some("sess_sem"), 3)
        .await
        .expect("hybrid search");
    assert!(!hybrid_hits.is_empty());
    assert!(hybrid_hits[0].content.contains("SQLite FTS5"));
    assert!(hybrid_hits[0].semantic_rank.is_some());
    assert!(hybrid_hits[0].fts_rank.is_some());

    // Verify core v35 schema version is untouched
    let schema_ver: i64 = db
        .with_read(|conn| {
            let v = conn.query_row("SELECT version FROM schema_version LIMIT 1", [], |r| {
                r.get(0)
            })?;
            Ok(v)
        })
        .expect("schema_version");
    assert_eq!(schema_ver, 35);

    // Verify ExtensionsConfig::semantic round-trip
    let mut cfg = HermesConfig::default();
    assert!(cfg.extensions.is_default());
    cfg.extensions.semantic = SemanticMemoryConfig {
        enabled: true,
        provider: "openai_compat".to_string(),
        model: "text-embedding-3-small".to_string(),
        base_url: Some("http://127.0.0.1:11434/v1".to_string()),
        api_key_env: Some("OPENAI_API_KEY".to_string()),
        dimensions: 1536,
        rrf_alpha: 0.6,
        rrf_k: 60.0,
    };
    assert!(!cfg.extensions.is_default());
}

#[tokio::test]
async fn test_openai_compat_embedding_provider_wiremock() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .and(header("authorization", "Bearer test-emb-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "object": "list",
            "data": [
                { "object": "embedding", "index": 1, "embedding": [0.0, 3.0, 4.0] },
                { "object": "embedding", "index": 0, "embedding": [3.0, 4.0, 0.0] }
            ],
            "model": "text-embedding-3-small"
        })))
        .mount(&server)
        .await;

    let provider = OpenAiCompatEmbeddingProvider::new(
        server.uri(),
        Some("test-emb-key".to_string()),
        "text-embedding-3-small",
        3,
    )
    .expect("create provider");

    assert_eq!(provider.model_name(), "text-embedding-3-small");
    assert_eq!(provider.dimensions(), 3);

    let vecs = provider
        .embed_batch(&["first text".to_string(), "second text".to_string()])
        .await
        .expect("embed_batch");

    assert_eq!(vecs.len(), 2);
    // Index 0 sorted first & L2-normalized: [3,4,0] -> [0.6, 0.8, 0.0]
    assert!((vecs[0][0] - 0.6).abs() < 1e-5);
    assert!((vecs[0][1] - 0.8).abs() < 1e-5);
    assert!(vecs[0][2].abs() < 1e-5);
    // Index 1 sorted second & L2-normalized: [0,3,4] -> [0.0, 0.6, 0.8]
    assert!(vecs[1][0].abs() < 1e-5);
    assert!((vecs[1][1] - 0.6).abs() < 1e-5);
    assert!((vecs[1][2] - 0.8).abs() < 1e-5);
}
