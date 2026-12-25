//! Core `clarify` toolset: hard-barrier interactive user clarification tool
//! mirrored from `./reference/hermes-agent/tools/clarify_tool.py`.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use hermes_types::Result;
use hermes_types::traits::{Tool, ToolContext};
use hermes_types::wire::{ToolDefinition, ToolResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const MAX_CHOICES: usize = 4;
pub const MAX_QUESTIONS: usize = 5;
pub const RECOMMENDED_LABEL: &str = "(Recommended)";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClarifyQuestion {
    pub qid: String,
    pub question: String,
    pub choices: Option<Vec<String>>,
    pub choices_offered: Option<Vec<String>>,
    pub multi_select: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClarifyReply {
    pub answers: BTreeMap<String, Value>,
    pub outcome: String,
    #[serde(default)]
    pub notice: Option<String>,
}

/// Platform-injected interactive clarification callback (CLI / TUI / Gateway).
#[async_trait]
pub trait ClarifyHandler: Send + Sync {
    async fn ask(&self, questions: Vec<ClarifyQuestion>, ctx: &ToolContext)
    -> Result<ClarifyReply>;
}

fn strip_recommended(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed
        .to_ascii_lowercase()
        .ends_with(&RECOMMENDED_LABEL.to_ascii_lowercase())
    {
        trimmed[..trimmed.len() - RECOMMENDED_LABEL.len()]
            .trim()
            .to_string()
    } else {
        trimmed.to_string()
    }
}

fn mark_recommended(choices: &[String]) -> Vec<String> {
    if choices.len() < 2 {
        return choices.to_vec();
    }
    let first = choices[0].trim();
    if first != strip_recommended(first) {
        return choices.to_vec();
    }
    let mut out = Vec::with_capacity(choices.len());
    out.push(format!("{first} {RECOMMENDED_LABEL}"));
    out.extend_from_slice(&choices[1..]);
    out
}

/// `clarify` tool (hard barrier, non-parallel).
pub struct ClarifyTool {
    handler: Option<Arc<dyn ClarifyHandler>>,
}

impl ClarifyTool {
    pub fn new(handler: Option<Arc<dyn ClarifyHandler>>) -> Self {
        Self { handler }
    }
}

#[async_trait]
impl Tool for ClarifyTool {
    fn name(&self) -> &str {
        "clarify"
    }

    fn toolset(&self) -> &str {
        "clarify"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "clarify".to_string(),
            description:
                "Ask the user 1-5 structured multiple-choice or open-ended clarification questions."
                    .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "questions": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 5,
                        "items": {
                            "type": "object",
                            "properties": {
                                "question": { "type": "string" },
                                "choices": { "type": "array", "items": { "type": "string" } },
                                "multi_select": { "type": "boolean" }
                            },
                            "required": ["question"]
                        }
                    }
                },
                "required": ["questions"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolResult> {
        if ctx.is_subagent {
            return Ok(ToolResult::error(
                "clarify tool is not available inside delegated subagents",
            ));
        }
        let Some(raw_questions) = args.get("questions").and_then(Value::as_array) else {
            return Ok(ToolResult::error("questions must be a non-empty array"));
        };
        if raw_questions.is_empty() || raw_questions.len() > MAX_QUESTIONS {
            return Ok(ToolResult::error(format!(
                "questions must contain between 1 and {MAX_QUESTIONS} items"
            )));
        }

        let mut normalized = Vec::with_capacity(raw_questions.len());
        for (idx, item) in raw_questions.iter().enumerate() {
            let text = item
                .get("question")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if text.is_empty() {
                return Ok(ToolResult::error(format!(
                    "questions[{idx}].question must be non-empty text"
                )));
            }
            let choices_offered: Option<Vec<String>> = item
                .get("choices")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .take(MAX_CHOICES)
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
                .filter(|v| !v.is_empty());
            let decorated = choices_offered.as_deref().map(mark_recommended);
            let multi_select = item
                .get("multi_select")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                && choices_offered.is_some();

            normalized.push(ClarifyQuestion {
                qid: format!("q{idx}"),
                question: text.to_string(),
                choices: decorated,
                choices_offered,
                multi_select,
            });
        }

        let Some(handler) = &self.handler else {
            return Ok(ToolResult::error(
                "Clarify tool is not available in this non-interactive execution context.",
            ));
        };

        let reply = handler.ask(normalized.clone(), ctx).await?;
        let mut responses = Vec::with_capacity(normalized.len());
        for q in &normalized {
            let raw = reply.answers.get(&q.qid);
            let (status, user_response) = match raw {
                Some(Value::String(s)) if !s.trim().is_empty() => {
                    ("answered", Value::String(strip_recommended(s)))
                }
                Some(Value::Array(arr)) if !arr.is_empty() => {
                    let cleaned: Vec<Value> = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|s| Value::String(strip_recommended(s)))
                        .collect();
                    ("answered", Value::Array(cleaned))
                }
                Some(_) => ("skipped", Value::Null),
                None => ("unanswered", Value::Null),
            };
            responses.push(json!({
                "question": q.question,
                "choices_offered": q.choices_offered,
                "status": status,
                "user_response": user_response,
            }));
        }

        let mut payload = json!({
            "responses": responses,
            "outcome": reply.outcome,
        });
        if let Some(notice) = reply.notice {
            payload["notice"] = json!(notice);
        }
        Ok(ToolResult::text(payload.to_string()))
    }
}
