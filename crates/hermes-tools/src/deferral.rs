//! Tool Search progressive-disclosure bridge (`tools/deferral.py`):
//! `tool_search`, `tool_describe`, and `tool_call` for deferred MCP/plugin tools.

use hermes_types::wire::{ToolDefinition, ToolResult};
use serde_json::{Value, json};

use crate::arg_coercion::{TOOL_CALL_NAME, TOOL_DESCRIBE_NAME, TOOL_SEARCH_NAME};

/// Return the 3 bridge tool definitions when deferred tools are present.
pub fn bridge_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: TOOL_SEARCH_NAME.to_string(),
            description: "Search deferred tools by keyword or category.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query matching tool name or description" },
                    "limit": { "type": "integer", "description": "Maximum results to return (default 10)" }
                },
                "required": ["query"]
            }),
        },
        ToolDefinition {
            name: TOOL_DESCRIBE_NAME.to_string(),
            description: "Fetch the full JSON parameter schema for one or more deferred tools."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "names": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "List of tool names to describe"
                    },
                    "name": { "type": "string", "description": "Single tool name to describe" }
                }
            }),
        },
        ToolDefinition {
            name: TOOL_CALL_NAME.to_string(),
            description: "Invoke one or more deferred tools by name and JSON arguments."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "calls": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": { "type": "string" },
                                "arguments": { "type": "object" }
                            },
                            "required": ["name"]
                        }
                    }
                },
                "required": ["calls"]
            }),
        },
    ]
}

/// Execute `tool_search` inline against the deferred tool catalog.
pub fn execute_tool_search(args: &Value, deferred: &[ToolDefinition]) -> ToolResult {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(10)
        .clamp(1, 50) as usize;

    let tokens: Vec<&str> = query.split_whitespace().collect();
    let mut matches: Vec<(usize, &ToolDefinition)> = deferred
        .iter()
        .filter_map(|def| {
            let hay = format!(
                "{} {}",
                def.name.to_ascii_lowercase(),
                def.description.to_ascii_lowercase()
            );
            if tokens.is_empty() {
                return Some((1, def));
            }
            let score = tokens.iter().filter(|t| hay.contains(**t)).count();
            if score > 0 { Some((score, def)) } else { None }
        })
        .collect();

    matches.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    let items: Vec<Value> = matches
        .into_iter()
        .take(limit)
        .map(|(_, d)| {
            json!({
                "name": d.name,
                "description": d.description,
            })
        })
        .collect();

    ToolResult::text(
        serde_json::to_string_pretty(
            &json!({ "matches": items, "total_deferred": deferred.len() }),
        )
        .unwrap_or_else(|_| "{}".to_string()),
    )
}

/// Execute `tool_describe` inline against the deferred tool catalog.
pub fn execute_tool_describe(args: &Value, deferred: &[ToolDefinition]) -> ToolResult {
    let mut names: Vec<String> = Vec::new();
    if let Some(arr) = args.get("names").and_then(Value::as_array) {
        for v in arr {
            if let Some(s) = v.as_str() {
                names.push(s.to_owned());
            }
        }
    }
    if let Some(single) = args.get("name").and_then(Value::as_str) {
        names.push(single.to_owned());
    }

    let mut found = Vec::new();
    let mut missing = Vec::new();
    for name in names {
        if let Some(def) = deferred.iter().find(|d| d.name == name) {
            found.push(def);
        } else {
            missing.push(name);
        }
    }

    ToolResult::text(
        serde_json::to_string_pretty(&json!({ "tools": found, "missing": missing }))
            .unwrap_or_else(|_| "{}".to_string()),
    )
}
