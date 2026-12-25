//! External-process / ACP / Codex App-Server transport (`api_mode = "external_process"`).
//! Mirrored 1:1 from `agent/acp_openai_bridge.py`:
//! - `render_tool_bridge_sections`: injects `TOOL_CALL_CONTRACT` + JSON schemas into prompt
//! - `extract_tool_calls_from_text`: parses `<tool_call>{...}</tool_call>` XML blocks
//!   (with bare-JSON fallback and `acp_call_<ordinal>` ID synthesis) and strips consumed spans
//! - Subprocess stdio JSON-RPC invocation honoring `CancellationToken`

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::LazyLock;

use async_trait::async_trait;
use futures::stream;
use hermes_types::wire::{
    ApiMode, FinishReason, StreamEvent, ToolCall, ToolCallFunction, ToolDefinition,
};
use regex::Regex;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::{CompletionRequest, ProviderError, ProviderResult, ProviderTransport, TransportStream};

pub const TOOL_CALL_CONTRACT: &str = "Available tools (OpenAI function schema). When using a tool, emit ONLY <tool_call>{...}</tool_call> with one JSON object containing id/type/function{name,arguments}. arguments must be a JSON string.";

static TOOL_CALL_BLOCK_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"(?s)<tool_call>\s*(\{.*?\})\s*</tool_call>").expect("valid TOOL_CALL_BLOCK_RE")
});

static TOOL_CALL_JSON_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(
        r#"(?s)\{\s*"id"\s*:\s*"[^"]+"\s*,\s*"type"\s*:\s*"function"\s*,\s*"function"\s*:\s*\{.*?\}\s*\}"#,
    )
    .expect("valid TOOL_CALL_JSON_RE")
});

/// Render forwarded tool schemas into prompt sections (`render_tool_bridge_sections`).
pub fn render_tool_bridge_sections(tools: &[ToolDefinition]) -> Vec<String> {
    if tools.is_empty() {
        return Vec::new();
    }
    let specs: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "parameters": t.parameters,
            })
        })
        .collect();
    let rendered = serde_json::to_string(&specs).unwrap_or_else(|_| "[]".to_string());
    vec![format!("{TOOL_CALL_CONTRACT}\n{rendered}")]
}

fn parse_tool_call_json(raw_json: &str, ordinal: usize) -> Option<ToolCall> {
    let obj: Value = serde_json::from_str(raw_json).ok()?;
    let fn_obj = obj.get("function")?.as_object()?;
    let fn_name = fn_obj.get("name")?.as_str()?.trim();
    if fn_name.is_empty() {
        return None;
    }
    let fn_args = match fn_obj.get("arguments") {
        Some(Value::String(s)) => s.clone(),
        Some(other) => serde_json::to_string(other).unwrap_or_else(|_| "{}".to_string()),
        None => "{}".to_string(),
    };
    let call_id = obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("acp_call_{ordinal}"));

    Some(ToolCall {
        id: call_id,
        call_type: "function".to_string(),
        function: ToolCallFunction {
            name: fn_name.to_owned(),
            arguments: fn_args,
        },
        thought_signature: None,
        extra: BTreeMap::new(),
    })
}

/// Extract `<tool_call>{...}</tool_call>` blocks (or bare JSON fallback) from text,
/// returning `(tool_calls, cleaned_text)` with consumed spans stripped.
/// Mirrors `agent/acp_openai_bridge.py::extract_tool_calls_from_text`.
pub fn extract_tool_calls_from_text(text: &str) -> (Vec<ToolCall>, String) {
    if text.trim().is_empty() {
        return (Vec::new(), String::new());
    }

    let mut extracted = Vec::new();
    let mut consumed_spans: Vec<(usize, usize)> = Vec::new();

    for (re, group) in [
        (&*TOOL_CALL_BLOCK_RE, 1usize),
        (&*TOOL_CALL_JSON_RE, 0usize),
    ] {
        for caps in re.captures_iter(text) {
            let Some(full) = caps.get(0) else {
                continue;
            };
            let Some(body) = caps.get(group) else {
                continue;
            };
            if let Some(call) = parse_tool_call_json(body.as_str(), extracted.len() + 1) {
                extracted.push(call);
            }
            consumed_spans.push((full.start(), full.end()));
        }
        if !extracted.is_empty() {
            break;
        }
    }

    if consumed_spans.is_empty() {
        return (extracted, text.trim().to_owned());
    }

    consumed_spans.sort_by_key(|(s, _)| *s);
    let mut cleaned = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for (start, end) in consumed_spans {
        if start > cursor {
            cleaned.push_str(&text[cursor..start]);
        }
        cursor = cursor.max(end);
    }
    if cursor < text.len() {
        cleaned.push_str(&text[cursor..]);
    }

    (extracted, cleaned.trim().to_owned())
}

/// External-process stdio JSON-RPC transport (for ACP CLI providers / `codex_app_server`).
pub struct ExternalProcessTransport {
    command: String,
    args: Vec<String>,
}

impl ExternalProcessTransport {
    pub fn new(command: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            command: command.into(),
            args,
        }
    }
}

#[async_trait]
impl ProviderTransport for ExternalProcessTransport {
    fn api_mode(&self) -> ApiMode {
        ApiMode::ExternalProcess
    }

    async fn stream(
        &self,
        request: CompletionRequest,
        cancel: CancellationToken,
    ) -> ProviderResult<TransportStream> {
        let mut child = Command::new(&self.command)
            .args(&self.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;

        let mut stdin = child.stdin.take().ok_or_else(|| {
            ProviderError::Config("failed to capture subprocess stdin".to_string())
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            ProviderError::Config("failed to capture subprocess stdout".to_string())
        })?;

        let bridge_sections = render_tool_bridge_sections(&request.tools);
        let rpc_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "turn/create",
            "params": {
                "model": request.model,
                "messages": request.messages,
                "tool_bridge_sections": bridge_sections,
            }
        });
        let mut line = serde_json::to_string(&rpc_req)?;
        line.push('\n');
        stdin.write_all(line.as_bytes()).await?;
        stdin.flush().await?;
        drop(stdin);

        let mut reader = BufReader::new(stdout).lines();
        let mut raw_text = String::new();
        loop {
            let next_line = tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = child.kill().await;
                    return Err(ProviderError::Cancelled);
                }
                res = reader.next_line() => res?,
            };
            let Some(l) = next_line else {
                break;
            };
            if let Ok(v) = serde_json::from_str::<Value>(&l) {
                if let Some(delta) = v
                    .get("result")
                    .and_then(|r| r.get("content"))
                    .or_else(|| v.get("params").and_then(|p| p.get("delta")))
                    .and_then(Value::as_str)
                {
                    raw_text.push_str(delta);
                }
            } else {
                raw_text.push_str(&l);
                raw_text.push('\n');
            }
        }
        let _ = child.wait().await;

        let (tool_calls, cleaned_text) = extract_tool_calls_from_text(&raw_text);
        let mut events = Vec::new();
        if !cleaned_text.is_empty() {
            events.push(StreamEvent::TextDelta { text: cleaned_text });
        }
        let finish_reason = if tool_calls.is_empty() {
            FinishReason::Stop
        } else {
            for (idx, tc) in tool_calls.into_iter().enumerate() {
                events.push(StreamEvent::ToolCallDelta {
                    index: idx,
                    id: Some(tc.id),
                    name: Some(tc.function.name),
                    arguments_delta: tc.function.arguments,
                    thought_signature: tc.thought_signature,
                });
            }
            FinishReason::ToolCalls
        };
        events.push(StreamEvent::Done {
            finish_reason,
            usage: None,
        });

        Ok(Box::pin(stream::iter(events.into_iter().map(Ok))))
    }
}
