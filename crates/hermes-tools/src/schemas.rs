//! Tool JSON-Schema sanitization (`tools/schema_sanitizer.py`).
//! Ensures cross-provider compatibility (OpenAI, Anthropic, Bedrock, Gemini):
//! - Renames draft-07 `definitions` -> `$defs`
//! - Collapses nullable `anyOf: [{type: T}, {type: "null"}]` -> `{type: T}`
//! - Ensures root parameter schema always has `type: "object"` and `properties: {}`

use hermes_types::wire::ToolDefinition;
use serde_json::{Map, Value};

/// Sanitize a slice of `ToolDefinition`s for strict LLM providers.
pub fn sanitize_tool_schemas(tools: Vec<ToolDefinition>) -> Vec<ToolDefinition> {
    tools
        .into_iter()
        .map(|mut t| {
            t.parameters = sanitize_schema_value(t.parameters, true);
            t
        })
        .collect()
}

pub fn sanitize_schema_value(value: Value, is_root: bool) -> Value {
    let mut obj = match value {
        Value::Object(m) => m,
        _ if is_root => Map::new(),
        other => return other,
    };

    // Rename draft-07 `definitions` -> `$defs`
    if let Some(defs) = obj.remove("definitions") {
        obj.entry("$defs").or_insert(defs);
    }

    // Collapse nullable anyOf: [{type: T}, {type: "null"}] -> T
    if let Some(Value::Array(variants)) = obj.get("anyOf").cloned() {
        let non_null: Vec<Value> = variants
            .into_iter()
            .filter(|v| v.get("type").and_then(Value::as_str) != Some("null"))
            .collect();
        if non_null.len() == 1
            && let Some(Value::Object(inner)) = non_null.into_iter().next()
        {
            obj.remove("anyOf");
            for (k, v) in inner {
                obj.entry(k).or_insert(v);
            }
        }
    }

    // Recurse into properties & items
    if let Some(Value::Object(props)) = obj.get_mut("properties") {
        for v in props.values_mut() {
            let taken = std::mem::replace(v, Value::Null);
            *v = sanitize_schema_value(taken, false);
        }
    }
    if let Some(items) = obj.get_mut("items") {
        let taken = std::mem::replace(items, Value::Null);
        *items = sanitize_schema_value(taken, false);
    }

    if is_root {
        obj.entry("type")
            .or_insert_with(|| Value::String("object".to_string()));
        obj.entry("properties")
            .or_insert_with(|| Value::Object(Map::new()));
    }

    Value::Object(obj)
}
