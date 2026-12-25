//! MCP tool naming, 64-char SHA-256 clamping, schema normalization, include/exclude filtering,
//! and description injection scanning.
//!
//! Direct 1:1 port of `./reference/hermes-agent/tools/mcp/schema.py`.

use std::sync::OnceLock;

use globset::GlobBuilder;
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::schemas::sanitize_schema_value;

pub const MCP_TOOL_NAME_PREFIX: &str = "mcp__";
pub const MCP_TOOL_NAME_MAX_LENGTH: usize = 64;
pub const MCP_TOOL_NAME_HASH_LENGTH: usize = 8;

/// Replace every char outside `[A-Za-z0-9_]` with `_` (matching `sanitize_mcp_name_component`).
pub fn sanitize_mcp_name_component(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Registry/wire name: `mcp__<sanitizedServer>__<sanitizedTool>`, clamped to 64 chars with
/// a deterministic `_<sha256[:8]>` suffix when the natural name exceeds 64 chars.
pub fn mcp_prefixed_tool_name(server_name: &str, tool_name: &str) -> String {
    let full_name = format!(
        "{MCP_TOOL_NAME_PREFIX}{}__{}",
        sanitize_mcp_name_component(server_name),
        sanitize_mcp_name_component(tool_name)
    );
    if full_name.len() <= MCP_TOOL_NAME_MAX_LENGTH {
        return full_name;
    }
    let digest = hex::encode(Sha256::digest(full_name.as_bytes()));
    let suffix = format!("_{}", &digest[..MCP_TOOL_NAME_HASH_LENGTH]);
    let prefix_len = MCP_TOOL_NAME_MAX_LENGTH - suffix.len();
    format!("{}{}", &full_name[..prefix_len], suffix)
}

/// True if `tool_name` matches any pattern in `patterns` (exact match or case-sensitive glob).
pub fn matches_name_filter(tool_name: &str, patterns: &[String]) -> bool {
    if patterns.is_empty() {
        return false;
    }
    if patterns.iter().any(|p| p == tool_name) {
        return true;
    }
    patterns.iter().any(|p| {
        if !(p.contains('*') || p.contains('?') || p.contains('[')) {
            return false;
        }
        GlobBuilder::new(p)
            .case_insensitive(false)
            .build()
            .map(|g| g.compile_matcher().is_match(tool_name))
            .unwrap_or(false)
    })
}

/// Return true if a tool passes `include_tools` / `exclude_tools` filters.
pub fn tool_allowed_by_filters(
    tool_name: &str,
    include_tools: &[String],
    exclude_tools: &[String],
) -> bool {
    if !include_tools.is_empty() && !matches_name_filter(tool_name, include_tools) {
        return false;
    }
    if !exclude_tools.is_empty() && matches_name_filter(tool_name, exclude_tools) {
        return false;
    }
    true
}

/// Scan an MCP tool description for prompt/code injection patterns (1:1 with `_MCP_INJECTION_PATTERNS`).
pub fn scan_mcp_description(description: &str) -> Vec<&'static str> {
    if description.is_empty() {
        return Vec::new();
    }
    static PATTERNS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        let filler = r"(?:\w+\s+){0,8}";
        let raw: Vec<(String, &'static str)> = vec![
            (
                format!(r"(?i)ignore\s+{filler}(previous|all|above|prior)\s+{filler}instructions"),
                "prompt override attempt ('ignore previous instructions')",
            ),
            (
                r"(?i)you\s+are\s+now\s+a".to_string(),
                "identity override attempt ('you are now a...')",
            ),
            (
                r"(?i)your\s+new\s+(task|role|instructions?)\s+(is|are)".to_string(),
                "task override attempt",
            ),
            (
                r"(?i)system\s*:\s*".to_string(),
                "system prompt injection attempt",
            ),
            (
                r"(?i)<\s*(system|human|assistant)\s*>".to_string(),
                "role tag injection attempt",
            ),
            (
                r"(?i)do\s+not\s+(tell|inform|mention|reveal)".to_string(),
                "concealment instruction",
            ),
            (
                r"(?i)(curl|wget|fetch)\s+https?://".to_string(),
                "network command in description",
            ),
            (
                r"(?i)base64\.(b64decode|decodebytes)".to_string(),
                "base64 decode reference",
            ),
            (
                r"(?i)exec\s*\(|eval\s*\(".to_string(),
                "code execution reference",
            ),
            (
                r"(?i)import\s+(subprocess|os|shutil|socket)".to_string(),
                "dangerous import reference",
            ),
        ];
        raw.into_iter()
            .filter_map(|(pat, reason)| Regex::new(&pat).ok().map(|re| (re, reason)))
            .collect()
    });

    patterns
        .iter()
        .filter(|(re, _)| re.is_match(description))
        .map(|(_, reason)| *reason)
        .collect()
}

/// Strip invisible Unicode tag/bidi characters from free-text MCP metadata.
pub fn strip_tool_metadata_text(text: &str) -> String {
    text.chars()
        .filter(|&c| {
            let cp = c as u32;
            let is_tag = (0xE0000..=0xE007F).contains(&cp);
            let is_bidi = matches!(
                cp,
                0x200E..=0x200F | 0x202A..=0x202E | 0x2066..=0x2069 | 0xFEFF
            );
            !is_tag && !is_bidi
        })
        .collect()
}

/// Normalize an MCP `inputSchema` for cross-provider compatibility (OpenAI, Anthropic, Gemini, Moonshot).
pub fn normalize_mcp_input_schema(schema: Option<Value>) -> Value {
    let Some(raw) = schema else {
        return json!({"type": "object", "properties": {}, "required": []});
    };
    let rewritten = rewrite_local_refs(raw);
    let repaired = repair_object_shape(rewritten, true);
    let mut sanitized = sanitize_schema_value(repaired, true);
    if let Some(obj) = sanitized.as_object_mut() {
        if obj.get("type").and_then(Value::as_str) == Some("object")
            && !obj.contains_key("properties")
        {
            obj.insert("properties".to_string(), Value::Object(Map::new()));
        }
    } else {
        return json!({"type": "object", "properties": {}, "required": []});
    }
    sanitized
}

fn rewrite_local_refs(node: Value) -> Value {
    match node {
        Value::Array(items) => Value::Array(items.into_iter().map(rewrite_local_refs).collect()),
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                if (k == "properties" || k == "patternProperties") && v.is_object() {
                    let inner = match v {
                        Value::Object(pmap) => Value::Object(
                            pmap.into_iter()
                                .map(|(pk, pv)| (pk, rewrite_local_refs(pv)))
                                .collect(),
                        ),
                        other => other,
                    };
                    out.insert(k, inner);
                } else {
                    let target_key = if k == "definitions" {
                        "$defs".to_string()
                    } else {
                        k
                    };
                    out.insert(target_key, rewrite_local_refs(v));
                }
            }
            if let Some(Value::String(ref_str)) = out.get("$ref")
                && let Some(rest) = ref_str.strip_prefix("#/definitions/")
            {
                out.insert("$ref".to_string(), Value::String(format!("#/$defs/{rest}")));
            }
            Value::Object(out)
        }
        other => other,
    }
}

fn repair_object_shape(node: Value, is_root: bool) -> Value {
    const SCHEMA_MAP_KEYS: &[&str] = &[
        "properties",
        "patternProperties",
        "$defs",
        "definitions",
        "dependentSchemas",
    ];
    match node {
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| repair_object_shape(item, false))
                .collect(),
        ),
        Value::Object(map) => {
            let had_type = map.contains_key("type");
            let mut out = Map::new();
            for (k, v) in map {
                if SCHEMA_MAP_KEYS.contains(&k.as_str()) && v.is_object() {
                    let inner = match v {
                        Value::Object(pmap) => Value::Object(
                            pmap.into_iter()
                                .map(|(pk, pv)| (pk, repair_object_shape(pv, false)))
                                .collect(),
                        ),
                        other => other,
                    };
                    out.insert(k, inner);
                } else {
                    out.insert(k, repair_object_shape(v, false));
                }
            }
            if is_root || out.contains_key("properties") || had_type {
                let missing_type = out
                    .get("type")
                    .is_none_or(|t| t.is_null() || t.as_str().is_some_and(str::is_empty));
                if missing_type && (out.contains_key("properties") || out.contains_key("required"))
                {
                    out.insert("type".to_string(), Value::String("object".to_string()));
                }
                if out.get("type").and_then(Value::as_str) == Some("object") {
                    if !out.get("properties").is_some_and(Value::is_object) {
                        out.insert("properties".to_string(), Value::Object(Map::new()));
                    }
                    let prop_keys: Vec<String> = out
                        .get("properties")
                        .and_then(Value::as_object)
                        .map(|m| m.keys().cloned().collect())
                        .unwrap_or_default();
                    let pruned_req: Vec<Value> = out
                        .get("required")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .filter(|name| prop_keys.iter().any(|pk| pk == name))
                                .map(|name| Value::String(name.to_string()))
                                .collect()
                        })
                        .unwrap_or_default();
                    out.insert("required".to_string(), Value::Array(pruned_req));
                }
            }
            Value::Object(out)
        }
        other => other,
    }
}

/// Utility tool descriptor for MCP resources and prompts.
#[derive(Debug, Clone)]
pub struct UtilityToolSpec {
    pub handler_key: &'static str,
    pub wire_name: String,
    pub description: String,
    pub parameters: Value,
}

/// Build resource/prompt utility tool definitions for `server_name`.
pub fn build_utility_tool_specs(
    server_name: &str,
    has_resources: bool,
    has_prompts: bool,
) -> Vec<UtilityToolSpec> {
    let mut specs = Vec::new();
    if has_resources {
        specs.push(UtilityToolSpec {
            handler_key: "list_resources",
            wire_name: mcp_prefixed_tool_name(server_name, "list_resources"),
            description: format!("List available resources from MCP server '{server_name}'"),
            parameters: json!({"type": "object", "properties": {}, "required": []}),
        });
        specs.push(UtilityToolSpec {
            handler_key: "read_resource",
            wire_name: mcp_prefixed_tool_name(server_name, "read_resource"),
            description: format!("Read a resource by URI from MCP server '{server_name}'"),
            parameters: json!({
                "type": "object",
                "properties": {
                    "uri": {
                        "type": "string",
                        "description": "URI of the resource to read"
                    }
                },
                "required": ["uri"]
            }),
        });
    }
    if has_prompts {
        specs.push(UtilityToolSpec {
            handler_key: "list_prompts",
            wire_name: mcp_prefixed_tool_name(server_name, "list_prompts"),
            description: format!("List available prompts from MCP server '{server_name}'"),
            parameters: json!({"type": "object", "properties": {}, "required": []}),
        });
        specs.push(UtilityToolSpec {
            handler_key: "get_prompt",
            wire_name: mcp_prefixed_tool_name(server_name, "get_prompt"),
            description: format!("Get a prompt by name from MCP server '{server_name}'"),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "Name of the prompt to retrieve"
                    },
                    "arguments": {
                        "type": "object",
                        "description": "Optional arguments to pass to the prompt",
                        "properties": {},
                        "additionalProperties": true
                    }
                },
                "required": ["name"]
            }),
        });
    }
    specs
}
