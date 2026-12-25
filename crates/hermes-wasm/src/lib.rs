//! Capability-scoped WebAssembly plugin sandbox (`hermes-wasm`, Fase 14).
//!
//! Runs untrusted third-party tool plugins inside `wasmtime` with:
//! - Hard CPU instruction metering (`consume_fuel`)
//! - Wall-clock timeout enforcement (`epoch_interruption` + `spawn_blocking`)
//! - Hard RAM limits (`StoreLimitsBuilder`)
//! - Default-deny capability manifest (`allowed_read_dirs`, `allowed_write_dirs`, `allowed_http_hosts`)
//! - Native `hermes_types::traits::Tool` adapter (`WasmToolAdapter`)

pub mod adapter;
pub mod manifest;
pub mod runtime;

pub use adapter::{WasmPluginLoader, WasmToolAdapter};
pub use manifest::{
    WasmPluginManifest, check_http_host_allowed, check_path_allowed, default_wasm_plugins_dir,
};
pub use runtime::{WasmError, WasmResult, WasmSandboxRuntime};
