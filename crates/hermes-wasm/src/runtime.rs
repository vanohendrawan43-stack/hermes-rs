//! Sandboxed `wasmtime` runtime with fuel metering, epoch wall-clock timeouts,
//! hard RAM limits (`StoreLimitsBuilder`), and capability-checked `hermes_env` host imports.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use thiserror::Error;
use wasmtime::{
    Caller, Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder, Trap,
};

use crate::manifest::{WasmPluginManifest, check_http_host_allowed, check_path_allowed};

/// Errors produced by the WASM plugin sandbox.
#[derive(Debug, Error)]
pub enum WasmError {
    #[error("manifest error: {0}")]
    Manifest(String),

    #[error("WASM compilation error: {0}")]
    Compile(String),

    #[error("WASM instantiation error: {0}")]
    Instantiation(String),

    #[error("WASM CPU fuel exhausted (limit reached)")]
    FuelExhausted,

    #[error("WASM execution timed out after {0} ms")]
    Timeout(u64),

    #[error("WASM memory limit exceeded ({0} MiB)")]
    MemoryLimit(u64),

    #[error("WASM capability denied: {0}")]
    CapabilityDenied(String),

    #[error("WASM guest ABI violation: {0}")]
    InvalidAbi(String),

    #[error("WASM guest trap: {0}")]
    GuestTrap(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub type WasmResult<T> = std::result::Result<T, WasmError>;

struct HostState {
    limits: StoreLimits,
    manifest: WasmPluginManifest,
    last_host_error: Option<String>,
}

/// Pre-compiled, capability-enforced WebAssembly plugin runtime.
#[derive(Clone)]
pub struct WasmSandboxRuntime {
    engine: Engine,
    module: Module,
    manifest: Arc<WasmPluginManifest>,
}

impl WasmSandboxRuntime {
    /// Compile raw `.wasm` bytes under `manifest` using a fuel + epoch-enabled `wasmtime::Engine`.
    pub fn from_bytes(wasm_bytes: &[u8], manifest: WasmPluginManifest) -> WasmResult<Self> {
        manifest.validate()?;
        let mut cfg = Config::new();
        cfg.consume_fuel(true);
        cfg.epoch_interruption(true);
        let engine = Engine::new(&cfg).map_err(|e| WasmError::Compile(e.to_string()))?;
        let module =
            Module::new(&engine, wasm_bytes).map_err(|e| WasmError::Compile(e.to_string()))?;
        Ok(Self {
            engine,
            module,
            manifest: Arc::new(manifest),
        })
    }

    /// Compile a `.wasm` file on disk under `manifest`.
    pub fn from_file(manifest: WasmPluginManifest) -> WasmResult<Self> {
        let bytes = fs::read(&manifest.wasm_file)?;
        Self::from_bytes(&bytes, manifest)
    }

    pub fn manifest(&self) -> &WasmPluginManifest {
        &self.manifest
    }

    /// Invoke the plugin's `hermes_alloc` / `hermes_invoke` ABI asynchronously on a blocking
    /// worker thread with hard fuel, RAM, and wall-clock epoch timeout enforcement.
    pub async fn invoke(&self, args_json: &str) -> WasmResult<String> {
        let engine = self.engine.clone();
        let module = self.module.clone();
        let manifest = (*self.manifest).clone();
        let input = args_json.to_string();
        let timeout_ms = manifest.timeout_ms;

        // Spawn a lightweight wall-clock timer that increments the engine epoch on deadline.
        let epoch_engine = engine.clone();
        let timer_handle = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(timeout_ms)).await;
            epoch_engine.increment_epoch();
        });

        let join_res =
            tokio::task::spawn_blocking(move || invoke_sync(&engine, &module, manifest, &input))
                .await;

        timer_handle.abort();

        match join_res {
            Ok(res) => res,
            Err(e) => Err(WasmError::GuestTrap(format!(
                "sandbox worker panicked: {e}"
            ))),
        }
    }
}

fn invoke_sync(
    engine: &Engine,
    module: &Module,
    manifest: WasmPluginManifest,
    input_json: &str,
) -> WasmResult<String> {
    let max_mem_bytes = (manifest.max_memory_mb as usize).saturating_mul(1024 * 1024);
    let max_mem_mb = manifest.max_memory_mb;
    let max_fuel = manifest.max_fuel;
    let timeout_ms = manifest.timeout_ms;

    let limits = StoreLimitsBuilder::new()
        .memory_size(max_mem_bytes)
        .instances(1)
        .tables(4)
        .memories(2)
        .build();

    let state = HostState {
        limits,
        manifest,
        last_host_error: None,
    };

    let mut store = Store::new(engine, state);
    store.limiter(|s| &mut s.limits);
    store
        .set_fuel(max_fuel)
        .map_err(|e| WasmError::Instantiation(e.to_string()))?;
    store.set_epoch_deadline(1);

    let mut linker: Linker<HostState> = Linker::new(engine);
    register_host_imports(&mut linker)?;

    let instance = linker.instantiate(&mut store, module).map_err(|e| {
        let msg = e.to_string();
        if msg.contains("memory")
            && (msg.contains("limit") || msg.contains("maximum") || msg.contains("allocate"))
        {
            WasmError::MemoryLimit(max_mem_mb)
        } else {
            WasmError::Instantiation(msg)
        }
    })?;

    let memory = instance
        .get_memory(&mut store, "memory")
        .ok_or_else(|| WasmError::InvalidAbi("guest must export linear 'memory'".to_string()))?;

    let alloc_fn = instance
        .get_typed_func::<i32, i32>(&mut store, "hermes_alloc")
        .map_err(|e| {
            WasmError::InvalidAbi(format!("guest must export 'hermes_alloc(i32)->i32': {e}"))
        })?;
    let invoke_fn = instance
        .get_typed_func::<(i32, i32), i64>(&mut store, "hermes_invoke")
        .map_err(|e| {
            WasmError::InvalidAbi(format!(
                "guest must export 'hermes_invoke(i32,i32)->i64': {e}"
            ))
        })?;

    let input_bytes = input_json.as_bytes();
    let in_len = i32::try_from(input_bytes.len())
        .map_err(|_| WasmError::InvalidAbi("input JSON exceeds i32::MAX".to_string()))?;

    let in_ptr = alloc_fn
        .call(&mut store, in_len)
        .map_err(|e| map_trap(e, max_mem_mb, timeout_ms))?;
    if in_ptr < 0 {
        return Err(WasmError::MemoryLimit(max_mem_mb));
    }

    let start = in_ptr as usize;
    let end = start
        .checked_add(input_bytes.len())
        .ok_or_else(|| WasmError::InvalidAbi("guest input pointer overflow".to_string()))?;
    {
        let data = memory.data_mut(&mut store);
        if end > data.len() {
            return Err(WasmError::InvalidAbi(format!(
                "hermes_alloc returned out-of-bounds range {start}..{end} (memory len {})",
                data.len()
            )));
        }
        data[start..end].copy_from_slice(input_bytes);
    }

    let packed = invoke_fn
        .call(&mut store, (in_ptr, in_len))
        .map_err(|e| map_trap(e, max_mem_mb, timeout_ms))? as u64;

    if packed == u64::MAX {
        if let Some(ref host_err) = store.data().last_host_error {
            return Err(WasmError::CapabilityDenied(host_err.clone()));
        }
        return Err(WasmError::MemoryLimit(max_mem_mb));
    }

    let out_ptr = (packed >> 32) as usize;
    let out_len = (packed & 0xffff_ffff) as usize;
    let out_end = out_ptr
        .checked_add(out_len)
        .ok_or_else(|| WasmError::InvalidAbi("guest output pointer overflow".to_string()))?;

    let data = memory.data(&store);
    if out_end > data.len() {
        return Err(WasmError::InvalidAbi(format!(
            "hermes_invoke returned out-of-bounds slice {out_ptr}..{out_end} (memory len {})",
            data.len()
        )));
    }
    let out_str = std::str::from_utf8(&data[out_ptr..out_end])
        .map_err(|e| WasmError::InvalidAbi(format!("guest output is not valid UTF-8: {e}")))?;
    Ok(out_str.to_string())
}

fn map_trap(err: wasmtime::Error, max_mem_mb: u64, timeout_ms: u64) -> WasmError {
    if let Some(trap) = err.downcast_ref::<Trap>() {
        match trap {
            Trap::OutOfFuel => return WasmError::FuelExhausted,
            Trap::Interrupt => return WasmError::Timeout(timeout_ms),
            Trap::MemoryOutOfBounds | Trap::AllocationTooLarge => {
                return WasmError::MemoryLimit(max_mem_mb);
            }
            _ => {}
        }
    }
    let msg = err.to_string();
    if msg.contains("fuel") {
        WasmError::FuelExhausted
    } else if msg.contains("epoch") || msg.contains("interrupt") {
        WasmError::Timeout(timeout_ms)
    } else if msg.contains("memory") && (msg.contains("limit") || msg.contains("grow")) {
        WasmError::MemoryLimit(max_mem_mb)
    } else {
        WasmError::GuestTrap(msg)
    }
}

fn register_host_imports(linker: &mut Linker<HostState>) -> WasmResult<()> {
    // hermes_env::read_file(path_ptr, path_len, out_ptr, out_cap) -> i32
    // Returns bytes written >= 0 on success, -1 on capability denied, -2 on I/O or buffer error.
    linker
        .func_wrap(
            "hermes_env",
            "read_file",
            |mut caller: Caller<'_, HostState>,
             path_ptr: i32,
             path_len: i32,
             out_ptr: i32,
             out_cap: i32|
             -> i32 {
                let Some(path_str) = read_guest_str(&mut caller, path_ptr, path_len) else {
                    caller.data_mut().last_host_error = Some("invalid path slice".to_string());
                    return -2;
                };
                let allowed = caller.data().manifest.allowed_read_dirs.clone();
                let canon = match check_path_allowed(Path::new(&path_str), &allowed, false) {
                    Ok(p) => p,
                    Err(e) => {
                        caller.data_mut().last_host_error = Some(e.to_string());
                        return -1;
                    }
                };
                let bytes = match fs::read(&canon) {
                    Ok(b) => b,
                    Err(e) => {
                        caller.data_mut().last_host_error = Some(format!("read failed: {e}"));
                        return -2;
                    }
                };
                write_guest_bytes(&mut caller, out_ptr, out_cap, &bytes)
            },
        )
        .map_err(|e| WasmError::Instantiation(e.to_string()))?;

    // hermes_env::write_file(path_ptr, path_len, data_ptr, data_len) -> i32
    // Returns 0 on success, -1 on capability denied, -2 on I/O error.
    linker
        .func_wrap(
            "hermes_env",
            "write_file",
            |mut caller: Caller<'_, HostState>,
             path_ptr: i32,
             path_len: i32,
             data_ptr: i32,
             data_len: i32|
             -> i32 {
                let Some(path_str) = read_guest_str(&mut caller, path_ptr, path_len) else {
                    caller.data_mut().last_host_error = Some("invalid path slice".to_string());
                    return -2;
                };
                let Some(payload) = read_guest_bytes(&mut caller, data_ptr, data_len) else {
                    caller.data_mut().last_host_error = Some("invalid data slice".to_string());
                    return -2;
                };
                let allowed = caller.data().manifest.allowed_write_dirs.clone();
                let canon = match check_path_allowed(Path::new(&path_str), &allowed, true) {
                    Ok(p) => p,
                    Err(e) => {
                        caller.data_mut().last_host_error = Some(e.to_string());
                        return -1;
                    }
                };
                match fs::write(&canon, payload) {
                    Ok(()) => 0,
                    Err(e) => {
                        caller.data_mut().last_host_error = Some(format!("write failed: {e}"));
                        -2
                    }
                }
            },
        )
        .map_err(|e| WasmError::Instantiation(e.to_string()))?;

    // hermes_env::http_get(url_ptr, url_len, out_ptr, out_cap) -> i32
    // Returns bytes written >= 0 on success, -1 on capability denied, -2 on network/buffer error.
    linker
        .func_wrap(
            "hermes_env",
            "http_get",
            |mut caller: Caller<'_, HostState>,
             url_ptr: i32,
             url_len: i32,
             out_ptr: i32,
             out_cap: i32|
             -> i32 {
                let Some(url_str) = read_guest_str(&mut caller, url_ptr, url_len) else {
                    caller.data_mut().last_host_error = Some("invalid url slice".to_string());
                    return -2;
                };
                let allowed_hosts = caller.data().manifest.allowed_http_hosts.clone();
                let max_bytes = caller.data().manifest.max_http_response_bytes;
                let timeout_ms = caller.data().manifest.timeout_ms;
                let parsed = match check_http_host_allowed(&url_str, &allowed_hosts) {
                    Ok(u) => u,
                    Err(e) => {
                        caller.data_mut().last_host_error = Some(e.to_string());
                        return -1;
                    }
                };
                let fetch_res = std::thread::spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(|e| format!("http runtime build: {e}"))?;
                    rt.block_on(async move {
                        let mut builder =
                            reqwest::Client::builder().timeout(Duration::from_millis(timeout_ms));
                        let host_lower = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
                        if host_lower == "127.0.0.1"
                            || host_lower == "localhost"
                            || host_lower == "::1"
                            || host_lower == "[::1]"
                        {
                            builder = builder.no_proxy();
                        }
                        let client = builder
                            .build()
                            .map_err(|e| format!("http client build: {e}"))?;
                        let resp = client
                            .get(parsed)
                            .send()
                            .await
                            .map_err(|e| format!("http get failed: {e}"))?;
                        let bytes = resp
                            .bytes()
                            .await
                            .map_err(|e| format!("http body read: {e}"))?;
                        if bytes.len() > max_bytes {
                            return Err(format!(
                                "HTTP response ({} bytes) exceeds max_http_response_bytes ({max_bytes})",
                                bytes.len()
                            ));
                        }
                        Ok::<Vec<u8>, String>(bytes.to_vec())
                    })
                })
                .join()
                .unwrap_or_else(|_| Err("http worker thread panicked".to_string()));
                match fetch_res {
                    Ok(bytes) => write_guest_bytes(&mut caller, out_ptr, out_cap, &bytes),
                    Err(e) => {
                        caller.data_mut().last_host_error = Some(e);
                        -2
                    }
                }
            },
        )
        .map_err(|e| WasmError::Instantiation(e.to_string()))?;

    Ok(())
}

fn read_guest_bytes(caller: &mut Caller<'_, HostState>, ptr: i32, len: i32) -> Option<Vec<u8>> {
    if ptr < 0 || len < 0 {
        return None;
    }
    let mem = caller.get_export("memory")?.into_memory()?;
    let start = ptr as usize;
    let end = start.checked_add(len as usize)?;
    let data = mem.data(&*caller);
    data.get(start..end).map(|s| s.to_vec())
}

fn read_guest_str(caller: &mut Caller<'_, HostState>, ptr: i32, len: i32) -> Option<String> {
    let bytes = read_guest_bytes(caller, ptr, len)?;
    String::from_utf8(bytes).ok()
}

fn write_guest_bytes(
    caller: &mut Caller<'_, HostState>,
    out_ptr: i32,
    out_cap: i32,
    bytes: &[u8],
) -> i32 {
    if out_ptr < 0 || out_cap < 0 || bytes.len() > out_cap as usize {
        caller.data_mut().last_host_error = Some(format!(
            "guest output buffer too small: need {} bytes, cap {}",
            bytes.len(),
            out_cap
        ));
        return -2;
    }
    let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
        return -2;
    };
    let start = out_ptr as usize;
    let Some(end) = start.checked_add(bytes.len()) else {
        return -2;
    };
    let data = mem.data_mut(caller);
    if end > data.len() {
        return -2;
    }
    data[start..end].copy_from_slice(bytes);
    i32::try_from(bytes.len()).unwrap_or(-2)
}
