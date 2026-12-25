#![allow(clippy::unwrap_used, clippy::expect_used)]
//! End-to-end `ToolRegistry::dispatch` integration test for a real WAT-compiled WASM plugin (Fase 14).

use std::collections::BTreeMap;

use hermes_tools::builtin::register_wasm_plugins_from_dir;
use hermes_tools::registry::ToolRegistry;
use hermes_types::traits::{ToolContext, ToolDispatcher};
use hermes_types::wire::{ToolCall, ToolCallFunction};
use serde_json::json;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn test_wasm_plugin_loads_from_dir_and_dispatches_via_tool_registry() {
    // Real WASM plugin that echoes back the exact input JSON slice via hermes_alloc + hermes_invoke.
    let wat_src = r#"
        (module
            (memory (export "memory") 1)
            (func (export "hermes_alloc") (param i32) (result i32)
                i32.const 1024)
            (func (export "hermes_invoke") (param $ptr i32) (param $len i32) (result i64)
                (i64.or
                    (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                    (i64.extend_i32_u (local.get $len)))
            )
        )
    "#;
    let wasm_bytes = wat::parse_str(wat_src).expect("compile wat");

    let dir = TempDir::new().expect("tempdir");
    let plugin_dir = dir.path().join("echo_wasm");
    std::fs::create_dir_all(&plugin_dir).expect("mkdir plugin");
    std::fs::write(plugin_dir.join("echo.wasm"), &wasm_bytes).expect("write wasm");
    std::fs::write(
        plugin_dir.join("manifest.json"),
        serde_json::to_string_pretty(&json!({
            "name": "wasm_echo_tool",
            "description": "Echoes JSON arguments inside a WASM sandbox",
            "parameters": {
                "type": "object",
                "properties": { "msg": { "type": "string" } },
                "required": ["msg"]
            },
            "wasm_file": "echo.wasm",
            "max_memory_mb": 4,
            "max_fuel": 500000,
            "timeout_ms": 2000
        }))
        .expect("serialize manifest"),
    )
    .expect("write manifest");

    let registry = ToolRegistry::new();
    let names = register_wasm_plugins_from_dir(&registry, dir.path()).expect("register wasm");
    assert_eq!(names, vec!["wasm_echo_tool".to_string()]);

    let ctx = ToolContext {
        session_id: "wasm-sess-1".to_string(),
        task_id: "wasm-task-1".to_string(),
        platform: "cli".to_string(),
        cwd: dir.path().to_path_buf(),
        cancel_token: CancellationToken::new(),
        is_subagent: false,
        is_background_review: false,
    };

    let call = ToolCall {
        id: "call_wasm_1".to_string(),
        call_type: "function".to_string(),
        function: ToolCallFunction {
            name: "wasm_echo_tool".to_string(),
            arguments: json!({ "msg": "hello from wasmtime" }).to_string(),
        },
        thought_signature: None,
        extra: BTreeMap::new(),
    };

    let result = registry.dispatch(&call, &ctx).await.expect("dispatch wasm");
    assert!(
        !result.is_error,
        "unexpected error: {}",
        result.content.as_text()
    );
    let out: serde_json::Value =
        serde_json::from_str(&result.content.as_text()).expect("valid json output");
    assert_eq!(out["msg"], "hello from wasmtime");
}
