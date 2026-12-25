//! Argument coercion & `tool_call` bridge envelope normalization mirrored from
//! `tools/arg_coercion.py` & `session_rules/tool_call_entries.py`.

use serde_json::{Map, Value};

pub const TOOL_SEARCH_NAME: &str = "tool_search";
pub const TOOL_DESCRIBE_NAME: &str = "tool_describe";
pub const TOOL_CALL_NAME: &str = "tool_call";
pub const BRIDGE_TOOL_NAMES: &[&str] = &[TOOL_SEARCH_NAME, TOOL_DESCRIBE_NAME, TOOL_CALL_NAME];

/// Coerce common LLM argument serialization mistakes against a JSON schema:
/// - Stringified booleans (`"true"`/`"false"`) -> JSON bool
/// - Stringified integers/numbers (`"42"`) -> JSON number
/// - Stringified JSON arrays/objects -> parsed JSON array/object
pub fn coerce_tool_args(args: Value, schema: &Value) -> Value {
    let Value::Object(mut obj) = args else {
        return args;
    };
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return Value::Object(obj);
    };

    for (key, prop_schema) in props {
        let Some(val) = obj.get_mut(key) else {
            continue;
        };
        let expected_type = prop_schema.get("type").and_then(Value::as_str);
        if let (Some(expected), Value::String(s)) = (expected_type, val.clone()) {
            let trimmed = s.trim();
            match expected {
                "boolean" => match trimmed.to_ascii_lowercase().as_str() {
                    "true" | "1" => *val = Value::Bool(true),
                    "false" | "0" => *val = Value::Bool(false),
                    _ => {}
                },
                "integer" => {
                    if let Ok(n) = trimmed.parse::<i64>() {
                        *val = Value::Number(n.into());
                    }
                }
                "number" => {
                    if let Ok(f) = trimmed.parse::<f64>()
                        && let Some(num) = serde_json::Number::from_f64(f)
                    {
                        *val = Value::Number(num);
                    }
                }
                "array" | "object" => {
                    if let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
                        && ((expected == "array" && parsed.is_array())
                            || (expected == "object" && parsed.is_object()))
                    {
                        *val = parsed;
                    }
                }
                _ => {}
            }
        }
    }

    Value::Object(obj)
}

/// Normalized entry inside a `tool_call` bridge invocation.
#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedBridgeEntry {
    pub name: String,
    pub arguments: Map<String, Value>,
}

/// Validate and normalize `tool_call` arguments into a non-empty list of
/// `{name, arguments}` entries (`session_rules/tool_call_entries.py::normalize_tool_call_entries`).
pub fn normalize_tool_call_entries(args: &Value) -> Result<Vec<NormalizedBridgeEntry>, String> {
    let obj = args
        .as_object()
        .ok_or_else(|| "tool_call arguments must be a JSON object".to_string())?;

    let raw_calls_val = match obj.get("calls") {
        Some(v) => v.clone(),
        None => {
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if name.is_empty() {
                return Err(
                    "tool_call requires 'calls' (an array of {name, arguments})".to_string()
                );
            }
            let single_args = obj
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| Value::Object(Map::new()));
            Value::Array(vec![serde_json::json!({
                "name": name,
                "arguments": single_args
            })])
        }
    };

    let parsed_calls = match raw_calls_val {
        Value::String(s) => serde_json::from_str::<Value>(&s)
            .map_err(|e| format!("tool_call 'calls' is not valid JSON: {e}"))?,
        other => other,
    };

    let items = match parsed_calls {
        Value::Array(arr) if !arr.is_empty() => arr,
        Value::Object(single) => vec![Value::Object(single)],
        _ => {
            return Err(
                "tool_call 'calls' must be a non-empty array of {name, arguments}".to_string(),
            );
        }
    };

    let mut out = Vec::with_capacity(items.len());
    for (pos, raw) in items.into_iter().enumerate() {
        let entry_obj = raw.as_object().ok_or_else(|| {
            format!("tool_call calls[{pos}] must be an object with 'name' and 'arguments'")
        })?;
        let name = entry_obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if name.is_empty() {
            return Err(format!("tool_call calls[{pos}] requires a 'name'"));
        }
        if BRIDGE_TOOL_NAMES.contains(&name) {
            return Err(format!(
                "tool_call cannot invoke '{name}' (it is itself a bridge tool)"
            ));
        }

        let arg_map = match entry_obj.get("arguments") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::String(s)) if s.trim().is_empty() => Map::new(),
            Some(Value::String(s)) => {
                let parsed: Value = serde_json::from_str(s).map_err(|e| {
                    format!("tool_call calls[{pos}].arguments is not valid JSON: {e}")
                })?;
                parsed
                    .as_object()
                    .cloned()
                    .ok_or_else(|| format!("tool_call calls[{pos}].arguments must be an object"))?
            }
            Some(Value::Object(m)) => m.clone(),
            _ => {
                return Err(format!(
                    "tool_call calls[{pos}].arguments must be an object"
                ));
            }
        };

        out.push(NormalizedBridgeEntry {
            name: name.to_owned(),
            arguments: arg_map,
        });
    }

    Ok(out)
}
