# `hermes-rs` v2 Extensions Roadmap (Fase 10 – Fase 16)

> **Baseline:** Hermes v1.0.6 1:1 Rust port (`PARITY_MATRIX.md`: 100% `VERIFIED`, 9 crates, 76 tests).
> **Invariants:** Zero breaking changes to `state.db` v35 (20 core tables untouched; new tables use `ext_*` prefix), optional `extensions:` config block (default off), zero stubs, optional feature flags for heavy FFI dependencies.
> **Status Legend:** `PENDING` | `IN_PROGRESS` | `VERIFIED`

| Fase | Fitur Ekstensi | Target Crates / Modul | Status |
|---|---|---|---|
| **Fase 10** | **Smart Model Router & Hard Budget Guardrails** (`ext_budget_ledger`, pricing table, `BudgetGuard`, tiered `ModelRouter` + auto-escalation, CLI/runtime integration) | `hermes-types::config`, `traits`, `hermes-memory::budget`, `hermes-providers::router`, `hermes-core::loop_runner`, `hermes-cli` | `VERIFIED` |
| **Fase 11** | **Embedded Single-Binary Web Dashboard & Live Telemetry** (zero-Node embedded SPA, SSE telemetry waterfall, `ext_budget_ledger` observatory, visual editors for `memory`/`skills`/`cron`/`approvals`, `hermes dashboard`) | `crates/hermes-dashboard`, `hermes-gateway::platforms::api_server`, `hermes-cli` | `VERIFIED` |
| **Fase 12** | **Time-Travel Session Replay & Model A/B Eval** (`ext_replay_traces`, `ext_eval_runs`, `StubbedTools` vs `LiveTools` replay, parallel `run_ab_eval` diffing, `hermes replay` CLI) | `hermes-memory::replay`, `hermes-core::replay`, `hermes-cli` | `VERIFIED` |
| **Fase 13** | **Hybrid Semantic Memory — FTS5 + Vector Cosine + RRF** (`ext_embeddings`, `LocalHashEmbeddingProvider`, `OpenAiCompatEmbeddingProvider`, Reciprocal Rank Fusion, optional `local-onnx` feature flag, `session_search` hybrid/fts/semantic) | `hermes-types::config`, `hermes-memory::semantic`, `hermes-tools::builtin::session_search` | `VERIFIED` |
| **Fase 14** | **WASM Plugin Sandbox** (`wasmtime` v36 capability-scoped tool plugins, default-deny manifest, fuel/epoch/memory limits, `hermes_env` host ABI, `WasmToolAdapter` + `WasmPluginLoader`, `hermes plugins`) | `crates/hermes-wasm`, `hermes-types::config`, `hermes-tools`, `hermes-cli` | `VERIFIED` |
| **Fase 15** | **Native OS Sandbox (Windows Job Objects), Background Service & System Tray** (Win32 Job Object `KILL_ON_JOB_CLOSE` + memory/process limits, `LocalBackend` integration, cross-OS `ServiceManager`, `HeadlessTrayBackend` + `tray` feature flag, `hermes service`) | `crates/hermes-os`, `hermes-types::config`, `hermes-sandbox::local`, `hermes-cli` | `VERIFIED` |
| **Fase 16** | **Offline Voice Pipeline — Wake-Word, VAD, STT & TTS** (RIFF/WAVE PCM16 codec, RMS+ZCR `VadSegmenter`, `WakeWordDetector`, `HttpSttEngine`/`CliWhisperSttEngine`, `HttpTtsEngine`/`PiperCliTtsEngine`, `VoiceSessionController` + barge-in interrupt, optional `local-whisper` feature flag, `hermes voice` CLI) | `crates/hermes-voice`, `hermes-types::config`, `hermes-cli` | `VERIFIED` |
