#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Real WebAssembly (WAT-compiled) sandbox integration tests for Fase 14.

use std::path::PathBuf;

use hermes_wasm::{WasmError, WasmPluginManifest, WasmSandboxRuntime};
use serde_json::json;
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn base_manifest(name: &str) -> WasmPluginManifest {
    WasmPluginManifest {
        name: name.to_string(),
        description: "Test WASM plugin".to_string(),
        parameters: json!({ "type": "object", "properties": {} }),
        wasm_file: PathBuf::from("test.wasm"),
        toolset: "wasm".to_string(),
        max_memory_mb: 2,
        max_fuel: 100_000,
        timeout_ms: 3_000,
        allowed_read_dirs: Vec::new(),
        allowed_write_dirs: Vec::new(),
        allowed_http_hosts: Vec::new(),
        max_http_response_bytes: 65_536,
    }
}

#[tokio::test]
async fn test_wasm_fuel_exhaustion_stops_infinite_loop() {
    let wat_src = r#"
        (module
            (memory (export "memory") 1)
            (func (export "hermes_alloc") (param i32) (result i32)
                i32.const 1024)
            (func (export "hermes_invoke") (param i32 i32) (result i64)
                (loop $inf
                    br $inf)
                i64.const 0)
        )
    "#;
    let wasm = wat::parse_str(wat_src).expect("compile wat");
    let mut manifest = base_manifest("infinite_loop");
    manifest.max_fuel = 10_000;
    let rt = WasmSandboxRuntime::from_bytes(&wasm, manifest).expect("runtime");

    let err = rt.invoke("{}").await.expect_err("must exhaust fuel");
    assert!(
        matches!(err, WasmError::FuelExhausted),
        "expected FuelExhausted, got {err:?}"
    );
}

#[tokio::test]
async fn test_wasm_memory_limit_rejects_excessive_growth() {
    // Attempts to grow linear memory by 64 pages (4 MiB) under a 1 MiB StoreLimits cap.
    // `memory.grow` returns -1 when StoreLimits rejects it; guest returns u64::MAX sentinel.
    let wat_src = r#"
        (module
            (memory (export "memory") 1)
            (func (export "hermes_alloc") (param i32) (result i32)
                i32.const 1024)
            (func (export "hermes_invoke") (param i32 i32) (result i64)
                (if (i32.eq (memory.grow (i32.const 64)) (i32.const -1))
                    (then (return (i64.const -1))))
                i64.const 0)
        )
    "#;
    let wasm = wat::parse_str(wat_src).expect("compile wat");
    let mut manifest = base_manifest("mem_hog");
    manifest.max_memory_mb = 1;
    let rt = WasmSandboxRuntime::from_bytes(&wasm, manifest).expect("runtime");

    let err = rt.invoke("{}").await.expect_err("must hit memory limit");
    assert!(
        matches!(err, WasmError::MemoryLimit(1)),
        "expected MemoryLimit(1), got {err:?}"
    );
}

#[tokio::test]
async fn test_wasm_read_file_capability_and_traversal_defense() {
    // Guest takes raw file path as input slice, calls hermes_env::read_file(ptr, len, 4096, 4096),
    // and returns packed (4096 << 32) | n on success or -1 (u64::MAX) if denied.
    let wat_src = r#"
        (module
            (import "hermes_env" "read_file" (func $read_file (param i32 i32 i32 i32) (result i32)))
            (memory (export "memory") 1)
            (func (export "hermes_alloc") (param i32) (result i32)
                i32.const 1024)
            (func (export "hermes_invoke") (param $ptr i32) (param $len i32) (result i64)
                (local $n i32)
                (local.set $n (call $read_file (local.get $ptr) (local.get $len) (i32.const 4096) (i32.const 4096)))
                (if (i32.lt_s (local.get $n) (i32.const 0))
                    (then (return (i64.const -1))))
                (i64.or
                    (i64.shl (i64.const 4096) (i64.const 32))
                    (i64.extend_i32_u (local.get $n)))
            )
        )
    "#;
    let wasm = wat::parse_str(wat_src).expect("compile wat");

    let root = TempDir::new().expect("tempdir");
    let allowed_dir = root.path().join("allowed");
    let secret_dir = root.path().join("secret");
    std::fs::create_dir_all(&allowed_dir).expect("mkdir allowed");
    std::fs::create_dir_all(&secret_dir).expect("mkdir secret");

    let ok_file = allowed_dir.join("hello.txt");
    let secret_file = secret_dir.join("key.txt");
    std::fs::write(&ok_file, "sandbox-read-ok").expect("write ok");
    std::fs::write(&secret_file, "TOP_SECRET").expect("write secret");

    let mut manifest = base_manifest("fs_reader");
    manifest.allowed_read_dirs = vec![allowed_dir.clone()];
    let rt = WasmSandboxRuntime::from_bytes(&wasm, manifest).expect("runtime");

    // 1. Allowed file succeeds
    let out = rt
        .invoke(&ok_file.to_string_lossy())
        .await
        .expect("allowed read");
    assert_eq!(out, "sandbox-read-ok");

    // 2. Outside allowed_read_dirs is denied
    let err_out = rt
        .invoke(&secret_file.to_string_lossy())
        .await
        .expect_err("outside dir must be denied");
    assert!(
        matches!(err_out, WasmError::CapabilityDenied(_)),
        "expected CapabilityDenied, got {err_out:?}"
    );

    // 3. Path traversal `allowed/../secret/key.txt` is denied
    let traversal = allowed_dir.join("..").join("secret").join("key.txt");
    let err_trav = rt
        .invoke(&traversal.to_string_lossy())
        .await
        .expect_err("traversal must be denied");
    assert!(
        matches!(err_trav, WasmError::CapabilityDenied(_)),
        "expected CapabilityDenied for traversal, got {err_trav:?}"
    );
}

#[tokio::test]
async fn test_wasm_http_get_capability_allowlist_wiremock() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ping"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"pong":true}"#))
        .mount(&server)
        .await;

    let wat_src = r#"
        (module
            (import "hermes_env" "http_get" (func $http_get (param i32 i32 i32 i32) (result i32)))
            (memory (export "memory") 1)
            (func (export "hermes_alloc") (param i32) (result i32)
                i32.const 1024)
            (func (export "hermes_invoke") (param $ptr i32) (param $len i32) (result i64)
                (local $n i32)
                (local.set $n (call $http_get (local.get $ptr) (local.get $len) (i32.const 4096) (i32.const 4096)))
                (if (i32.lt_s (local.get $n) (i32.const 0))
                    (then (return (i64.const -1))))
                (i64.or
                    (i64.shl (i64.const 4096) (i64.const 32))
                    (i64.extend_i32_u (local.get $n)))
            )
        )
    "#;
    let wasm = wat::parse_str(wat_src).expect("compile wat");

    let allowed_host = server.address().to_string(); // e.g. "127.0.0.1:xxxxx"
    let mut manifest = base_manifest("http_fetcher");
    manifest.allowed_http_hosts = vec![allowed_host];
    let rt = WasmSandboxRuntime::from_bytes(&wasm, manifest).expect("runtime");

    // 1. Allowlisted wiremock URL succeeds
    let url = format!("{}/ping", server.uri());
    let body = rt.invoke(&url).await.expect("allowlisted http_get");
    assert_eq!(body, r#"{"pong":true}"#);

    // 2. Non-allowlisted host is denied immediately
    let err = rt
        .invoke("http://evil.example.com/exfiltrate")
        .await
        .expect_err("non-allowlisted host must be denied");
    assert!(
        matches!(err, WasmError::CapabilityDenied(_)),
        "expected CapabilityDenied, got {err:?}"
    );
}
