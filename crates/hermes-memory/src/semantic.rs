//! Hybrid Semantic Memory — Vector Cosine Storage (`ext_embeddings`), Pluggable
//! `EmbeddingProvider`s, and Reciprocal Rank Fusion (RRF) over SQLite FTS5 + Embeddings (Fase 13).
//!
//! Uses an isolated `ext_embeddings` table so the 20 core `state.db` v35 tables remain untouched.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::sqlite::{SearchHit, SessionDb};
use crate::{MemoryError, MemoryResult};

pub const DEFAULT_RRF_K: f64 = 60.0;
pub const DEFAULT_RRF_ALPHA: f64 = 0.5;
const BACKFILL_BATCH_SIZE: usize = 32;

/// Ensure the isolated `ext_embeddings` table and its session index exist on `db`.
pub fn ensure_embeddings_schema(db: &SessionDb) -> MemoryResult<()> {
    db.with_write_tx(|conn| {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS ext_embeddings (
                message_id INTEGER PRIMARY KEY,
                session_id TEXT NOT NULL,
                model TEXT NOT NULL,
                dims INTEGER NOT NULL,
                vector BLOB NOT NULL,
                updated_at REAL NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_ext_embeddings_sess
                ON ext_embeddings(session_id);",
        )?;
        Ok(())
    })
}

/// Encode a slice of `f32` values into compact little-endian bytes (4 bytes per element).
pub fn encode_vector_f32_le(vec: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vec.len() * 4);
    for &v in vec {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// Decode compact little-endian `f32` bytes back into `Vec<f32>`.
pub fn decode_vector_f32_le(bytes: &[u8]) -> MemoryResult<Vec<f32>> {
    if !bytes.len().is_multiple_of(4) {
        return Err(MemoryError::Validation {
            failure_class: "invalid_vector_blob".to_string(),
            message: format!(
                "vector blob byte length {} is not a multiple of 4",
                bytes.len()
            ),
        });
    }
    let (chunks, _) = bytes.as_chunks::<4>();
    let mut out = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        out.push(f32::from_le_bytes(*chunk));
    }
    Ok(out)
}

/// Normalize a vector in-place to unit L2 norm (leaves zero vectors unchanged).
pub fn l2_normalize(vec: &mut [f32]) {
    let norm_sq: f64 = vec.iter().map(|&v| (v as f64) * (v as f64)).sum();
    let norm = norm_sq.sqrt();
    if norm > 0.0 {
        for v in vec.iter_mut() {
            *v = ((*v as f64) / norm) as f32;
        }
    }
}

/// Compute L2-normalized cosine similarity in `[-1.0, 1.0]` between two equal-length vectors.
/// Returns `0.0` if lengths differ or either vector has zero norm.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0_f64;
    let mut norm_a = 0.0_f64;
    let mut norm_b = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let xf = x as f64;
        let yf = y as f64;
        dot += xf * yf;
        norm_a += xf * xf;
        norm_b += yf * yf;
    }
    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom == 0.0 {
        0.0
    } else {
        (dot / denom).clamp(-1.0, 1.0) as f32
    }
}

/// Pluggable asynchronous embedding provider trait.
#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    fn model_name(&self) -> &str;
    fn dimensions(&self) -> usize;
    async fn embed_batch(&self, texts: &[String]) -> MemoryResult<Vec<Vec<f32>>>;
}

/// Pure-Rust deterministic offline embedding provider using signed feature hashing over
/// lowercased words and character trigrams, L2-normalized.
#[derive(Debug, Clone)]
pub struct LocalHashEmbeddingProvider {
    model: String,
    dims: usize,
}

impl Default for LocalHashEmbeddingProvider {
    fn default() -> Self {
        Self::new(256)
    }
}

impl LocalHashEmbeddingProvider {
    pub fn new(dims: usize) -> Self {
        Self {
            model: "local-hash-v1".to_string(),
            dims: dims.max(16),
        }
    }

    pub fn embed_one(&self, text: &str) -> Vec<f32> {
        let mut vec = vec![0.0_f32; self.dims];
        let lower = text.to_lowercase();

        for raw_word in lower.split(|c: char| !c.is_alphanumeric()) {
            if raw_word.is_empty() {
                continue;
            }
            // Exact word feature (weight 2.0)
            let h_word = fnv1a_64(raw_word.as_bytes());
            let idx = (h_word as usize) % self.dims;
            let sign = if (h_word >> 63) == 0 {
                1.0_f32
            } else {
                -1.0_f32
            };
            vec[idx] += 2.0 * sign;

            // Character trigrams with boundary markers (weight 1.0) for morphological/typo overlap
            let padded = format!("^{raw_word}$");
            let chars: Vec<char> = padded.chars().collect();
            if chars.len() >= 3 {
                for window in chars.windows(3) {
                    let mut buf = [0u8; 12];
                    let mut pos = 0;
                    for &ch in window {
                        let encoded = ch.encode_utf8(&mut buf[pos..]);
                        pos += encoded.len();
                    }
                    let h_tri = fnv1a_64(&buf[..pos]);
                    let t_idx = (h_tri as usize) % self.dims;
                    let t_sign = if (h_tri >> 63) == 0 {
                        1.0_f32
                    } else {
                        -1.0_f32
                    };
                    vec[t_idx] += t_sign;
                }
            }
        }

        l2_normalize(&mut vec);
        vec
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[async_trait]
impl EmbeddingProvider for LocalHashEmbeddingProvider {
    fn model_name(&self) -> &str {
        &self.model
    }

    fn dimensions(&self) -> usize {
        self.dims
    }

    async fn embed_batch(&self, texts: &[String]) -> MemoryResult<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|t| self.embed_one(t)).collect())
    }
}

/// OpenAI-compatible HTTP `POST /v1/embeddings` provider (OpenAI, OpenRouter, Ollama, LM Studio).
#[derive(Debug, Clone)]
pub struct OpenAiCompatEmbeddingProvider {
    client: reqwest::Client,
    endpoint_url: String,
    api_key: Option<String>,
    model: String,
    dims: usize,
}

impl OpenAiCompatEmbeddingProvider {
    pub fn new(
        base_url: impl Into<String>,
        api_key: Option<String>,
        model: impl Into<String>,
        dims: usize,
    ) -> MemoryResult<Self> {
        let raw_base = base_url.into();
        let trimmed = raw_base.trim_end_matches('/');
        let endpoint_url = if trimmed.ends_with("/embeddings") {
            trimmed.to_string()
        } else if trimmed.ends_with("/v1") {
            format!("{trimmed}/embeddings")
        } else {
            format!("{trimmed}/v1/embeddings")
        };

        let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(30));
        if is_loopback_url(&endpoint_url) {
            builder = builder.no_proxy();
        }
        let client = builder
            .build()
            .map_err(|e| MemoryError::Io(std::io::Error::other(format!("http client: {e}"))))?;

        Ok(Self {
            client,
            endpoint_url,
            api_key,
            model: model.into(),
            dims,
        })
    }
}

fn is_loopback_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("://127.0.0.1") || lower.contains("://localhost") || lower.contains("://[::1]")
}

#[derive(Debug, Deserialize)]
struct OpenAiEmbeddingResponse {
    data: Vec<OpenAiEmbeddingDatum>,
}

#[derive(Debug, Deserialize)]
struct OpenAiEmbeddingDatum {
    index: usize,
    embedding: Vec<f32>,
}

#[async_trait]
impl EmbeddingProvider for OpenAiCompatEmbeddingProvider {
    fn model_name(&self) -> &str {
        &self.model
    }

    fn dimensions(&self) -> usize {
        self.dims
    }

    async fn embed_batch(&self, texts: &[String]) -> MemoryResult<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let mut req = self.client.post(&self.endpoint_url).json(&json!({
            "model": self.model,
            "input": texts,
        }));
        if let Some(ref key) = self.api_key
            && !key.trim().is_empty()
        {
            req = req.bearer_auth(key);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| MemoryError::Io(std::io::Error::other(format!("embeddings HTTP: {e}"))))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(MemoryError::Io(std::io::Error::other(format!(
                "embeddings API returned HTTP {status}: {body}"
            ))));
        }

        let mut parsed: OpenAiEmbeddingResponse = resp.json().await.map_err(|e| {
            MemoryError::Io(std::io::Error::other(format!(
                "embeddings JSON decode: {e}"
            )))
        })?;
        parsed.data.sort_by_key(|d| d.index);
        if parsed.data.len() != texts.len() {
            return Err(MemoryError::Validation {
                failure_class: "embedding_count_mismatch".to_string(),
                message: format!(
                    "expected {} embeddings, got {}",
                    texts.len(),
                    parsed.data.len()
                ),
            });
        }

        let mut out = Vec::with_capacity(parsed.data.len());
        for mut item in parsed.data {
            l2_normalize(&mut item.embedding);
            out.push(item.embedding);
        }
        Ok(out)
    }
}

/// Unified search hit returned by semantic and hybrid RRF search.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticSearchHit {
    pub message_id: i64,
    pub session_id: String,
    pub role: String,
    pub content: String,
    pub timestamp: f64,
    pub score: f64,
    pub semantic_rank: Option<usize>,
    pub fts_rank: Option<usize>,
    pub cosine: Option<f32>,
}

/// Fuse semantic-ranked hits and FTS5-ranked hits using Reciprocal Rank Fusion (RRF):
///
/// `score = alpha * (1.0 / (k + rank_semantic)) + (1.0 - alpha) * (1.0 / (k + rank_fts))`
pub fn rrf_fuse(
    semantic_hits: &[SemanticSearchHit],
    fts_hits: &[SearchHit],
    alpha: f64,
    k: f64,
    limit: usize,
) -> Vec<SemanticSearchHit> {
    let alpha = alpha.clamp(0.0, 1.0);
    let k = if k <= 0.0 { DEFAULT_RRF_K } else { k };
    let mut fused: BTreeMap<i64, SemanticSearchHit> = BTreeMap::new();

    for (idx, hit) in semantic_hits.iter().enumerate() {
        let rank = idx + 1;
        let contrib = alpha * (1.0 / (k + rank as f64));
        let mut entry = hit.clone();
        entry.score = contrib;
        entry.semantic_rank = Some(rank);
        entry.fts_rank = None;
        fused.insert(hit.message_id, entry);
    }

    for (idx, hit) in fts_hits.iter().enumerate() {
        let rank = idx + 1;
        let contrib = (1.0 - alpha) * (1.0 / (k + rank as f64));
        fused
            .entry(hit.message_id)
            .and_modify(|existing| {
                existing.score += contrib;
                existing.fts_rank = Some(rank);
            })
            .or_insert_with(|| SemanticSearchHit {
                message_id: hit.message_id,
                session_id: hit.session_id.clone(),
                role: hit.role.clone(),
                content: hit.content.clone(),
                timestamp: hit.timestamp,
                score: contrib,
                semantic_rank: None,
                fts_rank: Some(rank),
                cosine: None,
            });
    }

    let mut ranked: Vec<SemanticSearchHit> = fused.into_values().collect();
    ranked.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.message_id.cmp(&a.message_id))
    });
    ranked.truncate(limit);
    ranked
}

/// Hybrid Semantic Memory Index operating on `SessionDb` (`messages` + `messages_fts` + `ext_embeddings`).
pub struct SemanticMemoryIndex {
    db: Arc<SessionDb>,
    provider: Arc<dyn EmbeddingProvider>,
    rrf_alpha: f64,
    rrf_k: f64,
}

impl SemanticMemoryIndex {
    pub fn new(db: Arc<SessionDb>, provider: Arc<dyn EmbeddingProvider>) -> MemoryResult<Self> {
        ensure_embeddings_schema(&db)?;
        Ok(Self {
            db,
            provider,
            rrf_alpha: DEFAULT_RRF_ALPHA,
            rrf_k: DEFAULT_RRF_K,
        })
    }

    pub fn with_rrf(mut self, alpha: f64, k: f64) -> Self {
        self.rrf_alpha = alpha.clamp(0.0, 1.0);
        self.rrf_k = if k <= 0.0 { DEFAULT_RRF_K } else { k };
        self
    }

    pub fn provider(&self) -> &Arc<dyn EmbeddingProvider> {
        &self.provider
    }

    /// Check whether `ext_embeddings` contains at least one stored vector (optionally scoped to `session_id`).
    pub fn has_embeddings(&self, session_id: Option<&str>) -> MemoryResult<bool> {
        self.db.with_read(|conn| {
            let count: i64 = if let Some(sid) = session_id {
                conn.query_row(
                    "SELECT COUNT(*) FROM ext_embeddings WHERE session_id = ?1",
                    params![sid],
                    |r| r.get(0),
                )?
            } else {
                conn.query_row("SELECT COUNT(*) FROM ext_embeddings", [], |r| r.get(0))?
            };
            Ok(count > 0)
        })
    }

    /// Embed and upsert a single message into `ext_embeddings`.
    pub async fn index_message(
        &self,
        message_id: i64,
        session_id: &str,
        text: &str,
    ) -> MemoryResult<()> {
        let mut vecs = self.provider.embed_batch(&[text.to_string()]).await?;
        let Some(mut vec) = vecs.pop() else {
            return Ok(());
        };
        l2_normalize(&mut vec);
        let blob = encode_vector_f32_le(&vec);
        let dims = vec.len() as i64;
        let model = self.provider.model_name().to_string();
        let now = now_epoch_f64();

        self.db.with_write_tx(|conn| {
            conn.execute(
                "INSERT INTO ext_embeddings (message_id, session_id, model, dims, vector, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(message_id) DO UPDATE SET
                   session_id = excluded.session_id,
                   model = excluded.model,
                   dims = excluded.dims,
                   vector = excluded.vector,
                   updated_at = excluded.updated_at",
                params![message_id, session_id, model, dims, blob, now],
            )?;
            Ok(())
        })
    }

    /// Embed and store all messages in `session_id` that are missing an embedding for the current model.
    /// Returns the number of newly indexed messages.
    pub async fn backfill_session(&self, session_id: &str) -> MemoryResult<usize> {
        let model = self.provider.model_name().to_string();
        let pending: Vec<(i64, String)> = self.db.with_read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT m.id, COALESCE(m.content, '')
                 FROM messages m
                 LEFT JOIN ext_embeddings e
                   ON e.message_id = m.id AND e.model = ?2
                 WHERE m.session_id = ?1
                   AND e.message_id IS NULL
                   AND TRIM(COALESCE(m.content, '')) != ''
                 ORDER BY m.id ASC",
            )?;
            let rows = stmt
                .query_map(params![session_id, model], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })?;

        let mut indexed = 0usize;
        for chunk in pending.chunks(BACKFILL_BATCH_SIZE) {
            let texts: Vec<String> = chunk.iter().map(|(_, t)| t.clone()).collect();
            let embeddings = self.provider.embed_batch(&texts).await?;
            let now = now_epoch_f64();

            let encoded_rows: Vec<(i64, i64, Vec<u8>)> = chunk
                .iter()
                .zip(embeddings)
                .map(|((msg_id, _), mut vec)| {
                    l2_normalize(&mut vec);
                    let dims = vec.len() as i64;
                    let blob = encode_vector_f32_le(&vec);
                    (*msg_id, dims, blob)
                })
                .collect();

            let written = self.db.with_write_tx(|conn| {
                let mut stmt = conn.prepare(
                    "INSERT INTO ext_embeddings (message_id, session_id, model, dims, vector, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(message_id) DO UPDATE SET
                       session_id = excluded.session_id,
                       model = excluded.model,
                       dims = excluded.dims,
                       vector = excluded.vector,
                       updated_at = excluded.updated_at",
                )?;
                for (msg_id, dims, blob) in &encoded_rows {
                    stmt.execute(params![msg_id, session_id, model, dims, blob, now])?;
                }
                Ok(encoded_rows.len())
            })?;
            indexed += written;
        }
        Ok(indexed)
    }

    /// Pure vector cosine search over `ext_embeddings` joined with `messages`.
    pub async fn search_semantic(
        &self,
        query: &str,
        session_id: Option<&str>,
        limit: usize,
    ) -> MemoryResult<Vec<SemanticSearchHit>> {
        if query.trim().is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let mut q_vecs = self.provider.embed_batch(&[query.to_string()]).await?;
        let Some(mut q_vec) = q_vecs.pop() else {
            return Ok(Vec::new());
        };
        l2_normalize(&mut q_vec);
        let q_dims = q_vec.len() as i64;

        let rows: Vec<(i64, String, String, String, f64, Vec<u8>)> = self.db.with_read(|conn| {
            let mut out = Vec::new();
            if let Some(sid) = session_id {
                let mut stmt = conn.prepare(
                    "SELECT e.message_id, e.session_id, m.role, COALESCE(m.content, ''), m.timestamp, e.vector
                     FROM ext_embeddings e
                     JOIN messages m ON m.id = e.message_id
                     WHERE e.session_id = ?1 AND e.dims = ?2",
                )?;
                let iter = stmt.query_map(params![sid, q_dims], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                })?;
                for row in iter {
                    out.push(row?);
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT e.message_id, e.session_id, m.role, COALESCE(m.content, ''), m.timestamp, e.vector
                     FROM ext_embeddings e
                     JOIN messages m ON m.id = e.message_id
                     WHERE e.dims = ?1",
                )?;
                let iter = stmt.query_map(params![q_dims], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                })?;
                for row in iter {
                    out.push(row?);
                }
            }
            Ok(out)
        })?;

        let mut scored = Vec::with_capacity(rows.len());
        for (message_id, sid, role, content, timestamp, blob) in rows {
            if let Ok(vec) = decode_vector_f32_le(&blob) {
                let sim = cosine_similarity(&q_vec, &vec);
                scored.push(SemanticSearchHit {
                    message_id,
                    session_id: sid,
                    role,
                    content,
                    timestamp,
                    score: sim as f64,
                    semantic_rank: None,
                    fts_rank: None,
                    cosine: Some(sim),
                });
            }
        }

        scored.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| b.message_id.cmp(&a.message_id))
        });
        scored.truncate(limit);
        for (idx, hit) in scored.iter_mut().enumerate() {
            hit.semantic_rank = Some(idx + 1);
        }
        Ok(scored)
    }

    /// Hybrid FTS5 + Vector Cosine search fused with Reciprocal Rank Fusion (RRF).
    /// Gracefully falls back to pure FTS5 ranking if `ext_embeddings` is empty.
    pub async fn search_hybrid(
        &self,
        query: &str,
        session_id: Option<&str>,
        limit: usize,
    ) -> MemoryResult<Vec<SemanticSearchHit>> {
        if query.trim().is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let fetch_k = (limit * 4).max(20);
        let fts_raw = self.db.search_messages(query, fetch_k)?;
        let fts_hits: Vec<SearchHit> = fts_raw
            .into_iter()
            .filter(|h| session_id.is_none_or(|sid| h.session_id == sid))
            .collect();

        if !self.has_embeddings(session_id)? {
            return Ok(rrf_fuse(&[], &fts_hits, 0.0, self.rrf_k, limit));
        }

        let sem_hits = self.search_semantic(query, session_id, fetch_k).await?;
        Ok(rrf_fuse(
            &sem_hits,
            &fts_hits,
            self.rrf_alpha,
            self.rrf_k,
            limit,
        ))
    }
}

fn now_epoch_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}
