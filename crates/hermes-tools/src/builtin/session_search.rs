//! Core `session_search` toolset: SQLite FTS5 + Hybrid Semantic RRF conversation search,
//! session browsing, transcript reading, and optional `AuxiliaryLlm` summarization.

use std::sync::Arc;

use async_trait::async_trait;
use hermes_memory::semantic::{LocalHashEmbeddingProvider, SemanticMemoryIndex};
use hermes_memory::sqlite::SessionDb;
use hermes_types::Result;
use hermes_types::traits::{AuxiliaryLlm, AuxiliaryLlmRequest, Tool, ToolContext};
use hermes_types::wire::{Message, ToolDefinition, ToolResult};
use serde_json::{Value, json};

const MAX_READ_CONTENT_CHARS: usize = 2000;

/// `session_search` tool wired to `SessionDb` (FTS5 + Hybrid Semantic RRF) and optional `AuxiliaryLlm`.
pub struct SessionSearchTool {
    db: Arc<SessionDb>,
    auxiliary_llm: Option<Arc<dyn AuxiliaryLlm>>,
    semantic_index: Option<Arc<SemanticMemoryIndex>>,
}

impl SessionSearchTool {
    pub fn new(db: Arc<SessionDb>, auxiliary_llm: Option<Arc<dyn AuxiliaryLlm>>) -> Self {
        let semantic_index = SemanticMemoryIndex::new(
            Arc::clone(&db),
            Arc::new(LocalHashEmbeddingProvider::default()),
        )
        .ok()
        .map(Arc::new);
        Self {
            db,
            auxiliary_llm,
            semantic_index,
        }
    }

    pub fn with_semantic_index(mut self, index: Arc<SemanticMemoryIndex>) -> Self {
        self.semantic_index = Some(index);
        self
    }
}

#[async_trait]
impl Tool for SessionSearchTool {
    fn name(&self) -> &str {
        "session_search"
    }

    fn toolset(&self) -> &str {
        "session_search"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "session_search".to_string(),
            description: "Search past conversations with Hybrid (FTS5 + Vector Cosine RRF), FTS5, or Semantic search, read a session transcript, or browse recent sessions.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query" },
                    "mode": {
                        "type": "string",
                        "enum": ["hybrid", "fts", "semantic"],
                        "description": "Search mode: 'hybrid' (default, FTS5 + vector RRF with FTS5 fallback), 'fts', or 'semantic'"
                    },
                    "session_id": { "type": "string", "description": "Read or scope search to a specific session_id" },
                    "limit": { "type": "integer", "description": "Max hits/sessions to return (default 10)" },
                    "summarize": { "type": "boolean", "description": "Optional summary via AuxiliaryLlm" }
                }
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolResult> {
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let search_mode = args
            .get("mode")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("hybrid");
        let session_id = args
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(10)
            .clamp(1, 100) as usize;
        let summarize = args
            .get("summarize")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        // Mode 1: Search (`query` provided).
        if let Some(q) = query {
            let (effective_mode, filtered): (&str, Vec<Value>) = match search_mode {
                "fts" => {
                    let hits = match self.db.search_messages(q, limit * 3) {
                        Ok(h) => h,
                        Err(e) => {
                            return Ok(ToolResult::error(format!("session_search failed: {e}")));
                        }
                    };
                    let rows = hits
                        .into_iter()
                        .filter(|h| session_id.is_none_or(|sid| h.session_id == sid))
                        .take(limit)
                        .map(|h| {
                            let snippet: String =
                                h.content.chars().take(MAX_READ_CONTENT_CHARS).collect();
                            json!({
                                "message_id": h.message_id,
                                "session_id": h.session_id,
                                "role": h.role,
                                "snippet": snippet,
                                "timestamp": h.timestamp,
                                "rank": h.rank,
                            })
                        })
                        .collect();
                    ("fts", rows)
                }
                "semantic" => {
                    let Some(ref idx) = self.semantic_index else {
                        return Ok(ToolResult::error(
                            "semantic search index is not initialized".to_string(),
                        ));
                    };
                    let hits = match idx.search_semantic(q, session_id, limit).await {
                        Ok(h) => h,
                        Err(e) => {
                            return Ok(ToolResult::error(format!(
                                "semantic session_search failed: {e}"
                            )));
                        }
                    };
                    let rows = hits
                        .into_iter()
                        .map(|h| {
                            let snippet: String =
                                h.content.chars().take(MAX_READ_CONTENT_CHARS).collect();
                            json!({
                                "message_id": h.message_id,
                                "session_id": h.session_id,
                                "role": h.role,
                                "snippet": snippet,
                                "timestamp": h.timestamp,
                                "score": h.score,
                                "cosine": h.cosine,
                                "semantic_rank": h.semantic_rank,
                            })
                        })
                        .collect();
                    ("semantic", rows)
                }
                // "hybrid" (default) — graceful FTS5 fallback when ext_embeddings is empty.
                _ => {
                    let has_emb = self
                        .semantic_index
                        .as_ref()
                        .and_then(|idx| idx.has_embeddings(session_id).ok())
                        .unwrap_or(false);
                    if has_emb && let Some(ref idx) = self.semantic_index {
                        let hits = match idx.search_hybrid(q, session_id, limit).await {
                            Ok(h) => h,
                            Err(e) => {
                                return Ok(ToolResult::error(format!(
                                    "hybrid session_search failed: {e}"
                                )));
                            }
                        };
                        let rows = hits
                            .into_iter()
                            .map(|h| {
                                let snippet: String =
                                    h.content.chars().take(MAX_READ_CONTENT_CHARS).collect();
                                json!({
                                    "message_id": h.message_id,
                                    "session_id": h.session_id,
                                    "role": h.role,
                                    "snippet": snippet,
                                    "timestamp": h.timestamp,
                                    "score": h.score,
                                    "cosine": h.cosine,
                                    "semantic_rank": h.semantic_rank,
                                    "fts_rank": h.fts_rank,
                                })
                            })
                            .collect();
                        ("hybrid", rows)
                    } else {
                        let hits = match self.db.search_messages(q, limit * 3) {
                            Ok(h) => h,
                            Err(e) => {
                                return Ok(ToolResult::error(format!(
                                    "session_search failed: {e}"
                                )));
                            }
                        };
                        let rows = hits
                            .into_iter()
                            .filter(|h| session_id.is_none_or(|sid| h.session_id == sid))
                            .take(limit)
                            .map(|h| {
                                let snippet: String =
                                    h.content.chars().take(MAX_READ_CONTENT_CHARS).collect();
                                json!({
                                    "message_id": h.message_id,
                                    "session_id": h.session_id,
                                    "role": h.role,
                                    "snippet": snippet,
                                    "timestamp": h.timestamp,
                                    "rank": h.rank,
                                })
                            })
                            .collect();
                        ("fts_fallback", rows)
                    }
                }
            };

            let mut out = json!({
                "mode": "search",
                "search_mode": effective_mode,
                "query": q,
                "count": filtered.len(),
                "results": filtered,
            });

            if summarize
                && !filtered.is_empty()
                && let Some(aux) = &self.auxiliary_llm
            {
                let req = AuxiliaryLlmRequest {
                    task: "session_search_summary".to_string(),
                    messages: vec![
                        Message::system(
                            "Summarize the matching conversation excerpts concisely for the agent.",
                        ),
                        Message::user(format!("Query: {q}\n\nMatches:\n{}", out["results"])),
                    ],
                    model_override: None,
                    temperature: Some(0.1),
                    max_tokens: Some(400),
                };
                if let Ok(reply) = aux.call_llm(req).await
                    && let Some(content) = reply.content
                {
                    out["summary"] = json!(content.as_text());
                }
            }

            return Ok(ToolResult::text(out.to_string()));
        }

        // Mode 2: Read session transcript (`session_id` alone).
        if let Some(sid) = session_id {
            let messages = match self.db.get_messages(sid) {
                Ok(m) => m,
                Err(e) => return Ok(ToolResult::error(format!("failed to read session: {e}"))),
            };
            let rows: Vec<Value> = messages
                .into_iter()
                .take(limit)
                .map(|m| {
                    let text: String = m
                        .content
                        .map(|c| c.as_text().chars().take(MAX_READ_CONTENT_CHARS).collect())
                        .unwrap_or_default();
                    json!({
                        "role": m.role.as_str(),
                        "content": text,
                        "tool_name": m.tool_name,
                    })
                })
                .collect();
            return Ok(ToolResult::text(
                json!({
                    "mode": "read",
                    "session_id": sid,
                    "count": rows.len(),
                    "messages": rows,
                })
                .to_string(),
            ));
        }

        // Mode 3: Browse recent sessions.
        let sessions = match self.db.list_sessions(limit, false) {
            Ok(s) => s,
            Err(e) => return Ok(ToolResult::error(format!("failed to list sessions: {e}"))),
        };
        let rows: Vec<Value> = sessions
            .into_iter()
            .map(|s| {
                json!({
                    "session_id": s.id,
                    "source": s.source,
                    "model": s.model,
                    "title": s.title,
                    "message_count": s.message_count,
                    "started_at": s.started_at,
                })
            })
            .collect();
        Ok(ToolResult::text(
            json!({
                "mode": "browse",
                "count": rows.len(),
                "sessions": rows,
            })
            .to_string(),
        ))
    }
}
