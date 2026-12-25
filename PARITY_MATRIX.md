# Hermes-RS 1:1 Parity Matrix

> **Reference Source of Truth:** `./reference/hermes-agent` (`hermes-agent` v1.0.6, Nous Research)  
> **Target:** Cargo Workspace in `d:\hermes-rs`  
> **Status Legend:** `PENDING` | `VERIFIED` | `DONE` | `VERIFIED`

---

## 1. Cargo Workspace & External Rust Crates

### Workspace Crates
| Crate | Path | Responsibility | Status |
|---|---|---|---|
| `hermes-types` *(leaf)* | `crates/hermes-types` | Shared domain types, core abstraction traits (`Tool`, `ToolDispatcher`, `SubagentRunner`, `CronStore`, `ApprovalGate`, `AuxiliaryLlm`), `config.yaml` (v61), `HERMES_HOME`/profile resolution, `session_rules`, redaction, approval policy types, wire message/tool types | `VERIFIED` |
| `hermes-providers` | `crates/hermes-providers` | `ProviderTransport` trait, 5 transports (`chat_completions`, `anthropic_messages`, `codex_responses`, `bedrock_converse`, `external_process`), 37 provider profiles, auth/OAuth/credential pool, SSE streaming & tool-call parser, `AuxiliaryClient` | `VERIFIED` |
| `hermes-memory` | `crates/hermes-memory` | SQLite (`state.db` v35 + FTS5 v3), `MEMORY.md`/`USER.md`/`SOUL.md`, pluggable `MemoryProvider` trait, `agentskills.io` skill loader & progressive disclosure, background review & curator | `VERIFIED` |
| `hermes-sandbox` | `crates/hermes-sandbox` | `TerminalBackend` trait, Local, Docker, SSH, Modal (direct & managed), Daytona, Vercel Sandbox, long-lived process manager | `VERIFIED` |
| `hermes-tools` | `crates/hermes-tools` | `Tool` trait, `ToolRegistry`, parallel executor (path-scoped admission), 60 built-in tools + Tool Search bridge (`tool_search`/`tool_describe`/`tool_call`), MCP client (`stdio`, Streamable HTTP, SSE), `approval` engine | `VERIFIED` |
| `hermes-core` | `crates/hermes-core` | `AIAgent` runtime loop (`run_conversation`), `finish_reason` state machine, interrupt/steer/redirect, `ContextCompressor`, subagent delegation, system prompt builder | `VERIFIED` |
| `hermes-cli` | `crates/hermes-cli` | `hermes` & `hermes-acp` binaries, 72 CLI subcommands, interactive TUI/REPL (multiline, 70+ slash commands, streaming, 9 skins, modals), ACP stdio server, `tui_gateway` JSON-RPC/WS server | `VERIFIED` |
| `hermes-gateway` | `crates/hermes-gateway` | Multi-platform daemon (`GatewayRunner`), 4 built-in + 21 platform adapters, session routing/keys, DM pairing, Markdown chunking, API server (`:8642`), webhooks (`:8644`), `cron` scheduler, `bots` relay | `VERIFIED` |
| `hermes-batch` | `crates/hermes-batch` | Parallel trajectory generator (`batch_runner`), toolset distributions (17), ShareGPT export & redaction, `trajectory_compressor` | `VERIFIED` |

### Rust Ecosystem Crates Plan
| Category | Crates |
|---|---|
| Async Runtime & Concurrency | `tokio` (full), `tokio-util` (CancellationToken), `futures`, `async-trait`, `dashmap`, `parking_lot` |
| HTTP, SSE, WebSocket & TLS | `reqwest` (rustls-tls, stream, json, socks, multipart), `eventsource-stream`, `tokio-tungstenite`, `axum`, `tower`, `tower-http`, `hyper` |
| Serialization & Config | `serde`, `serde_json`, `serde_yaml_ng` (or `serde_yml`), `dotenvy`, `toml`, `jsonschema` |
| SQLite & FTS5 | `rusqlite` (`bundled`, `fts5`, `modern_sqlite`, `backup`, `functions`), `r2d2` / `deadpool-sqlite` |
| CLI & Interactive TUI | `clap` (derive, env, completions), `ratatui`, `crossterm`, `reedline` (or `rustyline`), `syntect`, `pulldown-cmark`, `arboard` |
| Error Handling & Observability | `thiserror`, `anyhow`, `tracing`, `tracing-subscriber`, `tracing-appender` |
| Crypto, Auth & Security | `sha2`, `hmac`, `hex`, `base64`, `jsonwebtoken`, `aws-sigv4`, `aws-smithy-eventstream`, `zeroize`, `rand`, `uuid`, `regex`, `globset`, `ignore`, `std::fs::File::lock` (`fs4` fallback) |
| Scheduling & Time | `chrono`, `chrono-tz`, `croner` (5-field cron) |
| Sandbox, Process & SSH | `bollard` (Docker), `russh`, `portable-pty`, `sysinfo` |
| MCP & ACP Protocols | Custom JSON-RPC 2.0 over `tokio::process` (`stdio`) + `reqwest` (Streamable HTTP / SSE) or `rmcp` |
| Testing | `wiremock`, `tempfile`, `insta` (golden/snapshot tests), `proptest`, `assert_cmd` |

---

## 2. Core Runtime & Configuration (`hermes-types` & `hermes-core`)

| Python Source (`./reference/hermes-agent`) | Target Rust Crate / Module | Notes / Parity Contract | Status |
|---|---|---|---|
| `hermes_constants.py`, `hermes_scope.py` | `hermes-types::paths`, `constants` | `HERMES_HOME`, `-p/--profile`, tombstones, `VALID_REASONING_EFFORTS`, `INDICATOR_STYLES`, defaults | `VERIFIED` |
| `hermes_yaml.py`, `hermes_cli/config.py`, `cli-config.yaml.example` | `hermes-types::config` | `config.yaml` schema (`_config_version: 61`), `.env` loading, env overrides | `VERIFIED` |
| `hermes_logging.py`, `agent/redaction/` | `hermes-types::redaction`, `logging` | Rotating logs (`agent/errors/gateway/gui.log`), `RedactingFormatter`, secret redaction | `VERIFIED` |
| `hermes_secret_port/` | `hermes-types::secrets` | `SecretStore` trait, local backend, fail-closed profile secret scope | `VERIFIED` |
| `session_rules/session_ids.py` | `hermes-types::session_rules` | `YYYYMMDD_HHMMSS_<hex>` + all 8 `SESSION_ID_RECOGNIZERS` | `VERIFIED` |
| `session_rules/surfaces.py` | `hermes-types::session_rules` | `created_surface()` mapping (`gui`→`desktop`, `local`/`unknown`→`None`) | `VERIFIED` |
| `session_rules/tool_result_order.py` | `hermes-types::session_rules` | `drop_stray_tool_results`, `prune_unanswered_tool_calls`, `order_tool_results_by_call` | `VERIFIED` |
| `session_rules/activity.py` | `hermes-memory::session_rules_ext` | Session activity timestamps & provenance helpers | `VERIFIED` |
| `session_rules/api_payloads.py` | `hermes-gateway::session_rules_gw` | API server session/message payload compaction (`hermes-retained:`, `AUDIO_OMITTED`) | `VERIFIED` |
| `session_rules/automation.py` | `hermes-gateway::session_rules_automation` | Automation (`GoalState`, `HeartbeatState`, `LoopState`) & completion folding rules | `VERIFIED` |
| `session_rules/checkpoints.py` | `hermes-core::session_rules_core` | Compaction item & checkpoint boundary rules | `VERIFIED` |
| `session_rules/display_kinds.py` | `hermes-memory::session_rules_ext` | Transcript display kind classification | `VERIFIED` |
| `session_rules/hosted_attachments.py` | `hermes-gateway::session_rules_gw` | Hosted attachment manifest validators & bounds | `VERIFIED` |
| `session_rules/hosted_rooms.py` | `hermes-gateway::session_rules_gw` | Hosted room identifiers, canonical JSON & bounds | `VERIFIED` |
| `session_rules/hosted_tasks.py` | `hermes-gateway::session_rules_gw` | Hosted driver task payload normalization & SHA-256 | `VERIFIED` |
| `session_rules/imports.py` | `hermes-cli::session_rules_imports` | Session portability import payload validation | `VERIFIED` |
| `session_rules/legacy_local.py` | `hermes-memory::session_rules_ext` | Legacy local session compatibility | `VERIFIED` |
| `session_rules/local_create.py` | `hermes-memory::session_rules_ext` | Local session creation invariants | `VERIFIED` |
| `session_rules/media.py` | `hermes-tools::session_rules_tools` | Hosted document & spillover/pruned archive refs | `VERIFIED` |
| `session_rules/onboarding_first_tasks.py` | `hermes-tools::session_rules_tools` | Onboarding eligible first-task selection | `VERIFIED` |
| `session_rules/onboarding_flow.py` | `hermes-tools::session_rules_tools` | Desktop onboarding beat state machine | `VERIFIED` |
| `session_rules/recovery.py` | `hermes-core::session_rules_core` | Incomplete batch recovery & ownership pairing | `VERIFIED` |
| `session_rules/replay_blocks.py` | `hermes-memory::session_rules_ext` | Transcript replay block assembly | `VERIFIED` |
| `session_rules/results.py` | `hermes-core::session_rules_core` | Tool result formatting & normalization rules | `VERIFIED` |
| `session_rules/route_entries.py` | `hermes-gateway::session` | Gateway `SessionSource`, `SessionEntry` & `build_session_key` | `VERIFIED` |
| `session_rules/safe_continuation.py` | `hermes-core::session_rules_core` | Safe continuation boundary rules | `VERIFIED` |
| `session_rules/state_compat.py` | `hermes-memory::session_rules_ext` | Legacy `state.db` compatibility shims | `VERIFIED` |
| `session_rules/timestamps.py` | `hermes-memory::session_rules_ext` | Monotonic timestamp helpers | `VERIFIED` |
| `session_rules/tool_call_entries.py` | `hermes-tools::arg_coercion` | Bridge vocabulary & legacy tool aliases | `VERIFIED` |
| `session_rules/tool_call_uids.py` | `hermes-core::session_rules_core` | Per-occurrence `{call_id: uid}` pairing | `VERIFIED` |
| `session_rules/tool_outcomes.py` | `hermes-core::session_rules_core` | Tool outcome classification | `VERIFIED` |
| `session_rules/turns.py` | `hermes-core::session_rules_core` | Full turn assembly & message sequence repair | `VERIFIED` |
| `session_rules/turn_spans.py` | `hermes-memory::session_rules_ext` | Turn span slicing & pagination | `VERIFIED` |
| `session_rules/user_provenance.py` | `hermes-gateway::session_rules_gw` | User provenance attribution & merged display identity | `VERIFIED` |
| `session_rules/voice_transcripts.py` | `hermes-tools::session_rules_tools` | Voice transcript window merging & metadata stripping | `VERIFIED` |
| `run_agent.py`, `agent/agent_init.py`, `agent/turn_facade.py` | `hermes-core::agent` | `AIAgent`, durable turn lease, `IterationBudget`, `run_budget_seconds` | `VERIFIED` |
| `agent/conversation_loop.py`, `turn_iteration_prep.py`, `turn_request_assembly.py`, `turn_preflight_gate.py` | `hermes-core::loop_runner` | `run_conversation`, prelude, inner retry loop, preflight context gate | `VERIFIED` |
| `agent/turn_response_check.py`, `turn_response_intake.py`, `turn_truncation.py`, `turn_final_response.py`, `turn_api_error.py` | `hermes-core::state_machine` | `finish_reason` (`stop`, `tool_calls`, `length`, `content_filter`, `incomplete`), truncation stitcher (32-char overlap, up to 4 nudges), 429/401/overflow failover | `VERIFIED` |
| `agent/interrupt_control.py` | `hermes-core::interrupt` | Cancellation-safe `interrupt`, `hard_interrupt`, `steer` (`SteerPart` receipts), `redirect`, `CompressionCommitFence` | `VERIFIED` |
| `agent/context_engine/`, `agent/context_compressor.py`, `agent/conversation_compression.py` | `hermes-core::compaction` | `ContextEngine` trait, `ContextCompressor` (50% threshold, protect head/tail, tool-result pruning, auxiliary LLM summary merge, micro/proactive prune) | `VERIFIED` |
| `agent/system_prompt.py`, `agent/prompt_builder.py`, `SOUL.md` | `hermes-core::prompt` | 3-tier system prompt (`stable` / `context` / `volatile`), KV-cache prefix stability | `VERIFIED` |
| `agent/subagents/` (29 modules) | `hermes-core::subagents` | `delegate_task`, parallel waves, background ledger, continuation/auto-resume, git worktrees, `DELEGATE_BLOCKED_TOOLS`, depth/concurrency caps | `VERIFIED` |
| `agent/think_scrubber.py`, `agent/message_sanitization.py`, `agent/agent_runtime_helpers.py` | `hermes-core::sanitize` | `<think>`/`<reasoning>` scrubbing, leaked XML stripping, malformed tool-call JSON repair | `VERIFIED` |
| `agent/checkpoints/`, `agent/shell_hooks/`, `agent/verify/` | `hermes-core::checkpoints`, `hooks` | Turn checkpoints, rewind/rollback, shell hooks, verification evidence | `VERIFIED` |

---

## 3. LLM Providers & Transports (`hermes-providers`)

| Python Source (`./reference/hermes-agent`) | Target Rust Crate / Module | Notes / Parity Contract | Status |
|---|---|---|---|
| `agent/transports/base.py`, `providers/base.py` | `hermes-providers::transport`, `profile` | `ProviderTransport` trait, `ProviderProfile`, normalized stream events | `VERIFIED` |
| `agent/transports/chat_completions.py`, `agent/chat_completion_helpers*.py` | `hermes-providers::chat_completions` | OpenAI-compatible SSE & non-stream, `_ToolCallAccumulator` (Ollama index-0 reuse, MiniMax resent names, Gemini `thought_signature`, bracket-depth scan) | `VERIFIED` |
| `agent/transports/anthropic.py`, `agent/anthropic_adapter.py`, `anthropic_thinking_replay.py` | `hermes-providers::anthropic` | Anthropic Messages SSE, signed thinking-block replay, `cache_control`, `sk-ant-oat01` OAuth vs API key | `VERIFIED` |
| `agent/transports/codex.py`, `agent/codex_responses_adapter.py` | `hermes-providers::responses_api` | OpenAI Responses API (`codex_responses`) SSE, `_StreamErrorEvent`, opaque reasoning-item replay | `VERIFIED` |
| `agent/transports/bedrock.py`, `agent/bedrock_adapter.py` | `hermes-providers::bedrock` | AWS Bedrock Converse / ConverseStream (SigV4 + AWS EventStream binary framing) | `VERIFIED` |
| `agent/transports/codex_app_server*.py`, `agent/acp_client.py`, `agent/acp_openai_bridge.py` | `hermes-providers::external_process` | `codex_app_server` stdio JSON-RPC & ACP external-process bridge (`<tool_call>` XML parser) | `VERIFIED` |
| `plugins/model-providers/actual/` | `hermes-providers::registry` | Actual Computer (`ACTUAL_API_KEY`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/ai-gateway/` | `hermes-providers::registry` | Vercel AI Gateway (`AI_GATEWAY_API_KEY`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/alibaba/` | `hermes-providers::registry` | Alibaba DashScope (`alibaba`, `alibaba-cn`, `alibaba-token-plan`, `alibaba-token-plan-cn`) | `VERIFIED` |
| `plugins/model-providers/alibaba-coding-plan/` | `hermes-providers::registry` | Alibaba Coding Plan (`alibaba-coding-plan`, `alibaba-coding-plan-cn`) | `VERIFIED` |
| `plugins/model-providers/anthropic/` | `hermes-providers::registry` | Anthropic (`ANTHROPIC_API_KEY`/`ANTHROPIC_TOKEN`/`CLAUDE_CODE_OAUTH_TOKEN`, `anthropic_messages`) | `VERIFIED` |
| `plugins/model-providers/arcee/` | `hermes-providers::registry` | Arcee AI (`ARCEEAI_API_KEY`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/azure-foundry/` | `hermes-providers::registry` | Azure Foundry (`AZURE_FOUNDRY_API_KEY`/`entra_id`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/bedrock/` | `hermes-providers::registry` | AWS Bedrock (`aws_sdk`, `bedrock_converse`) | `VERIFIED` |
| `plugins/model-providers/commandcode/` | `hermes-providers::registry` | CommandCode (`commandcode`, `commandcode-anthropic`) | `VERIFIED` |
| `plugins/model-providers/custom/` | `hermes-providers::registry` | Custom/Ollama/vLLM/llama.cpp (`custom`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/deepinfra/` | `hermes-providers::registry` | DeepInfra (`DEEPINFRA_API_KEY`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/deepseek/` | `hermes-providers::registry` | DeepSeek (`DEEPSEEK_API_KEY`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/fireworks/` | `hermes-providers::registry` | Fireworks AI (`FIREWORKS_API_KEY`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/gmi/` | `hermes-providers::registry` | GMI Cloud (`GMI_API_KEY`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/huggingface/` | `hermes-providers::registry` | HuggingFace (`HF_TOKEN`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/kilocode/` | `hermes-providers::registry` | KiloCode (`KILOCODE_API_KEY`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/kimi-coding/` | `hermes-providers::registry` | Kimi/Moonshot (`kimi-coding`, `kimi-coding-cn`, `KIMI_API_KEY`/`KIMI_CN_API_KEY`) | `VERIFIED` |
| `plugins/model-providers/lmstudio/` | `hermes-providers::registry` | LM Studio (`LM_API_KEY`, `http://127.0.0.1:1234/v1`) | `VERIFIED` |
| `plugins/model-providers/meta-ai/` | `hermes-providers::registry` | Meta Model API (`MODEL_API_KEY`/`META_API_KEY`, `codex_responses`) | `VERIFIED` |
| `plugins/model-providers/minimax/` | `hermes-providers::registry` | MiniMax (`minimax`, `minimax-cn`, `minimax-oauth`, `anthropic_messages`) | `VERIFIED` |
| `plugins/model-providers/nebius-token-factory/` | `hermes-providers::registry` | Nebius Token Factory (`NEBIUS_API_KEY`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/nous/` | `hermes-providers::registry` | Nous Research Portal (`NOUS_API_KEY` / `oauth_device_code`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/novita/` | `hermes-providers::registry` | NovitaAI (`NOVITA_API_KEY`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/nvidia/` | `hermes-providers::registry` | NVIDIA NIM (`NVIDIA_API_KEY`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/ollama-cloud/` | `hermes-providers::registry` | Ollama Cloud (`OLLAMA_API_KEY`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/openai-codex/` | `hermes-providers::registry` | OpenAI Codex (`oauth_external`, `codex_responses`) | `VERIFIED` |
| `plugins/model-providers/opencode-zen/` | `hermes-providers::registry` | OpenCode (`opencode-zen`, `opencode-go`) | `VERIFIED` |
| `plugins/model-providers/openrouter/` | `hermes-providers::registry` | OpenRouter (`OPENROUTER_API_KEY`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/qwen-oauth/` | `hermes-providers::registry` | Qwen Portal (`QWEN_API_KEY` / `oauth_external`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/router/` | `hermes-providers::registry` | Ramp Router (`RAMP_ROUTER_API_KEY`, `codex_responses`) | `VERIFIED` |
| `plugins/model-providers/stepfun/` | `hermes-providers::registry` | StepFun (`STEPFUN_API_KEY`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/tencent-tokenhub/` | `hermes-providers::registry` | Tencent TokenHub (`TOKENHUB_API_KEY`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/upstage/` | `hermes-providers::registry` | Upstage Solar (`UPSTAGE_API_KEY`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/vertex/` | `hermes-providers::registry` | Google Vertex AI (`vertex` OAuth2/ADC, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/xai/` | `hermes-providers::registry` | xAI Grok (`XAI_API_KEY`, `codex_responses`) | `VERIFIED` |
| `plugins/model-providers/xiaomi/` | `hermes-providers::registry` | Xiaomi MiMo (`XIAOMI_API_KEY`, `chat_completions`) | `VERIFIED` |
| `plugins/model-providers/zai/` | `hermes-providers::registry` | Z.AI GLM (`GLM_API_KEY`/`ZAI_API_KEY`, `chat_completions`) | `VERIFIED` |
| `hermes_cli/auth.py`, `agent/credential_pool/` | `hermes-providers::auth` | API key, multi-key `CredentialPool` rotation, `sk-ant-oat01` OAuth detection, `key_cmd` (`VERIFIED`); interactive OAuth flows (Nous device code, PKCE loopback, Vertex/Azure exchange) scheduled in Fase 7 (`hermes auth`/`login`) | `DONE` |
| `agent/auxiliary_client.py` | `hermes-providers::auxiliary` | Auxiliary LLM client (`call_llm`) for compression, summaries, smart approval, review | `VERIFIED` |

---

## 4. Persistence, Memory & Skills (`hermes-memory`)

| Python Source (`./reference/hermes-agent`) | Target Rust Crate / Module | Notes / Parity Contract | Status |
|---|---|---|---|
| `sqlite_support.py`, `persistence/sqlite/_holder.py`, `_backend.py` | `hermes-memory::sqlite::connection` | Writer lock + `BEGIN IMMEDIATE` jittered retry, read-only pool, WAL fallback, macOS `checkpoint_fullfsync`, `application_id`, periodic PASSIVE checkpoint | `VERIFIED` |
| `persistence/sqlite/_schema_ddl.py`, `_schema.py` | `hermes-memory::sqlite::schema` | Exact `state.db` `SCHEMA_VERSION = 35` (all 20 tables, triggers, indexes), `FTS_STORAGE_VERSION = 3` (`messages_fts` + `messages_fts_trigram` external-content views & triggers), declarative column reconciler | `VERIFIED` |
| `persistence/` repositories, `hermes_state.py`, `persistence_assembly.py` | `hermes-memory::sqlite::repos` | Sessions, messages, FTS5 search, `session_model_usage`, `runtime_epoch`, `session_admissions`, `worker_executions`, `gateway_routing`, `compression_locks`, `session_turn_leases`, `async_delegations`, `resumable_subagents` | `VERIFIED` |
| `session_retention.py`, `storage_*.py` | `hermes-memory::retention` | Auto-archive (3d), auto-prune (90d), auto-vacuum (30d / 0.25 freelist), 20,000-msg guard, disk reserve | `VERIFIED` |
| `tools/memory_tool.py`, `tools/memory_tool_store.py` | `hermes-memory::files` | `MEMORY.md` (2200 chars), `USER.md` (1375 chars), `SOUL.md`, `\n§\n` delimiter, file lock + atomic write, drift backup, threat scan, frozen session prompt snapshot, atomic batch `add`/`patch`/`remove` | `VERIFIED` |
| `agent/memory_provider.py`, `agent/memory_manager.py`, `plugins/memory/` | `hermes-memory::provider` | `MemoryProvider` trait, egress redaction, `_StuckCallGate` circuit breaker, prefetch/sync hooks | `VERIFIED` |
| `agent/skill_utils.py`, `tools/skills_tool.py`, `tools/skills_sync.py` | `hermes-memory::skills::loader` | `agentskills.io` YAML frontmatter, 4-tier search roots (`project > local > create_dir > external`), bundled manifest sync, progressive disclosure (L0 index → L1 `skills_list` → L2 `skill_view` → L3 support files), repeat-view dedup | `VERIFIED` |
| `tools/skill_manager_tool.py`, `skill_manager_*.py`, `tools/skills_guard.py` | `hermes-memory::skills::manager` | Atomic `skill_manage` batch (`create`/`patch`/`write_file`/`remove_file`/`delete`), `.locks/`, security guard | `VERIFIED` |
| `tools/skills_hub*.py`, `tools/skill_usage.py` | `hermes-memory::skills::hub` | Hub search/install/tap/quarantine/audit (`~/.hermes/skills/.hub/`), `.usage.json` | `VERIFIED` |
| `agent/background_review.py`, `agent/review_signals.py`, `agent/curator*.py` | `hermes-memory::curator` | Per-turn background memory/skill review (10-turn / 10-iter triggers, 2s foreground cancel), 7-day inactivity skill curator (archive-only + `tar.gz` backup) | `VERIFIED` |

---

## 5. Terminal Sandboxes (`hermes-sandbox`)

| Python Source (`./reference/hermes-agent`) | Target Rust Crate / Module | Notes / Parity Contract | Status |
|---|---|---|---|
| `terminal_backends/environment.py`, `environment_processes.py`, `backends.py` | `hermes-sandbox::backend` | `TerminalBackend` trait, spawn-per-call `bash -c` + env-snapshot + CWD persistence, `LongLivedProcess` manager | `VERIFIED` |
| `terminal_backends/local.py` | `hermes-sandbox::local` | Local host execution (POSIX `bash` / Windows shell/PTY), `uses_host_filesystem = true` | `VERIFIED` |
| `terminal_backends/docker.py` | `hermes-sandbox::docker` | Docker container sandbox (`bollard` / `HERMES_DOCKER_BINARY`), mount guards, egress controls, orphan reaper | `VERIFIED` |
| `terminal_backends/ssh.py` | `hermes-sandbox::ssh` | Remote SSH execution, ControlMaster/persistent session, file sync, env passthrough | `VERIFIED` |
| `terminal_backends/modal.py`, `managed_modal.py` | `hermes-sandbox::modal` | Modal cloud sandbox (direct REST/gRPC & Nous Tool Gateway managed mode) | `VERIFIED` |
| `terminal_backends/daytona.py` | `hermes-sandbox::daytona` | Daytona cloud sandbox (`DAYTONA_API_KEY` REST API) | `VERIFIED` |
| `terminal_backends/vercel_sandbox.py` | `hermes-sandbox::vercel` | Vercel Sandbox (`node24`/`node22`/`python3.13`, token/OIDC REST API) | `VERIFIED` |
| `terminal_backends/device.py` | `hermes-sandbox::device` | Bound user-device backend | `VERIFIED` |

---

## 6. Tools, Approval Engine & MCP Client (`hermes-tools`)

### Core Tool Infrastructure
| Python Source (`./reference/hermes-agent`) | Target Rust Crate / Module | Notes / Parity Contract | Status |
|---|---|---|---|
| `tools/registry.py`, `tools/schemas.py`, `tools/calls.py`, `tools/arg_coercion.py`, `tools/deferral.py` | `hermes-tools::registry`, `schemas`, `arg_coercion`, `deferral` | `Tool` trait, scoped registry, `check_fn` 30s TTL cache, schema sanitizer, Tool Search bridge (`tool_search`, `tool_describe`, `tool_call`) | `VERIFIED` |
| `tools/toolsets.py`, `model_tools.py`, `toolsets.py` | `hermes-tools::toolsets` | `_HERMES_CORE_TOOLS` (41), static & platform `hermes-*` toolsets, dynamic plugin/MCP merge | `VERIFIED` |
| `agent/tool_executor.py`, `agent/tool_dispatch_helpers.py` | `hermes-tools::executor` | Parallel batch planner (`_MAX_TOOL_WORKERS = 8`, 420s timeout, hard barriers, path-scoped reader/writer locking, ordered landing) | `VERIFIED` |
| `approval/gate.py`, `context.py`, `floors.py`, `yolo.py`, `preapproved.py` | `hermes-tools::approval` | Thread-safe approval gate, hardline floor, session/permanent grants, `yolo`/`preapproved` modes | `VERIFIED` |
| `approval/detection/` (25 detectors: `patterns`, `windows_hardline`, `wmic`, `fetch_exec`, `pipe_launchers`, `git_options`, `remote_vcs`, `remote_power`, `hermes_store`, `applescript`, `variation_selectors`, `sudo_stdin`, etc.) | `hermes-tools::approval::detection` | Hardline unconditional blocklist + 25+ POSIX/Windows dangerous-command detectors & invisible Unicode obfuscation | `VERIFIED` |
| `approval/tool_policy.py` | `hermes-tools::approval::policy` | `approvals.tools` fnmatch glob rules (`tool` / `tool(arg=glob)`), strict precedence `deny > ask > allow`, fail-closed, SHA-256 grant digest | `VERIFIED` |
| `approval/smart.py` | `hermes-tools::approval` | Smart guardian LLM via `AuxiliaryLlm` + consecutive-denial circuit breaker (threshold 3) | `VERIFIED` |
| `approval/write_approval.py`, `threat_patterns.py` | `hermes-tools::approval` | Memory/skill write scanning & approval gating | `VERIFIED` |
| `tools/mcp/` | `hermes-tools::mcp` (`protocol`, `naming`, `stdio`, `http`, `mod`) | `McpManager`, `stdio` (`kill_on_drop` + orphan PID ledger + isolated stderr), Streamable HTTP (`Mcp-Session-Id`, mTLS, proxy, bearer, loopback bypass), Legacy SSE (explicit + 400/404/405/406/411 auto-fallback), `mcp__<server>__<tool>` (64-char SHA-256 clamp), resources/prompts utility tools, circuit breaker (3 errors / 60s cooldown), parked server revival | `VERIFIED` |

### All 60 Built-in Tools + 3 Bridge Tools
| Toolset | Tool Name(s) | Python Source | Target Rust Module | Status |
|---|---|---|---|---|
| `file` | `read_file`, `write_file`, `patch`, `search_files` | `tools/builtin/files/tool.py` | `hermes-tools::builtin::files` | `VERIFIED` |
| `terminal` | `terminal`, `process_manage` | `tools/terminal_tool.py`, `process_manage_tool.py` | `hermes-tools::builtin::terminal` | `VERIFIED` |
| `web` | `web_search`, `web_extract` | `tools/web_tools.py` | `hermes-tools::builtin::web` | `VERIFIED` |
| `skills` | `skills_list`, `skill_view`, `skill_manage` | `tools/skills_tool.py`, `skill_manager_tool.py` | `hermes-tools::builtin::skills` | `VERIFIED` |
| `memory` | `memory` | `tools/memory_tool.py` | `hermes-tools::builtin::memory` | `VERIFIED` |
| `session_search` | `session_search` | `tools/session_search_tool.py` | `hermes-tools::builtin::session_search` | `VERIFIED` |
| `todo` | `todo_list` | `tools/todo_tool.py` | `hermes-tools::builtin::todo` | `VERIFIED` |
| `clarify` | `clarify` | `tools/clarify_tool.py` | `hermes-tools::builtin::clarify` | `VERIFIED` |
| `delegation` | `delegate_task` | `tools/delegate_task_tool.py` | `hermes-tools::builtin::delegation` | `VERIFIED` |
| `cronjob` | `cronjob_manage` | `tools/cronjob_tools.py` | `hermes-tools::builtin::cronjob` | `VERIFIED` |
| `code_execution` | `execute_code` | `tools/code_execution_tool.py` | `hermes-tools::builtin::code_execution` | `VERIFIED` |
| `vision` / `video` | `vision_analyze`, `video_analyze` | `tools/vision_tools.py` | `hermes-tools::builtin::vision` | `VERIFIED` |
| `image_gen` / `video_gen` | `image_generate`, `video_generate` | `tools/image_generation_tool.py`, `video_generation_tool.py` | `hermes-tools::builtin::media_gen` | `VERIFIED` |
| `tts` | `text_to_speech` | `tools/tts_tool.py`, `speech/` | `hermes-tools::builtin::tts` | `VERIFIED` |
| `browser` | `browser_exec`, `browser_cdp`, `browser_dialog`, `browser_vault` | `tools/browser_*.py`, `browser/` | `hermes-tools::builtin::browser` | `VERIFIED` |
| `computer_use` | `computer_use` | `tools/computer_use_tool.py` | `hermes-tools::builtin::computer_use` | `VERIFIED` |
| `connections` / `catalog` | `manage_connections`, `manage_catalog` | `tools/connectors/tool.py` | `hermes-tools::builtin::connectors` | `VERIFIED` |
| `discord` / `discord_admin` | `discord`, `discord_admin` | `tools/discord_tool.py` | `hermes-tools::builtin::discord` | `VERIFIED` |
| `kanban` | `kanban_show` | `tools/kanban_tools.py` | `hermes-tools::builtin::kanban` | `VERIFIED` |
| `kanban` | `kanban_list` | `tools/kanban_tools.py` | `hermes-tools::builtin::kanban` | `VERIFIED` |
| `kanban` | `kanban_create` | `tools/kanban_tools.py` | `hermes-tools::builtin::kanban` | `VERIFIED` |
| `kanban` | `kanban_complete` | `tools/kanban_tools.py` | `hermes-tools::builtin::kanban` | `VERIFIED` |
| `kanban` | `kanban_block` | `tools/kanban_tools.py` | `hermes-tools::builtin::kanban` | `VERIFIED` |
| `kanban` | `kanban_unblock` | `tools/kanban_tools.py` | `hermes-tools::builtin::kanban` | `VERIFIED` |
| `kanban` | `kanban_request_review` | `tools/kanban_tools.py` | `hermes-tools::builtin::kanban` | `VERIFIED` |
| `kanban` | `kanban_request_changes` | `tools/kanban_tools.py` | `hermes-tools::builtin::kanban` | `VERIFIED` |
| `kanban` | `kanban_heartbeat` | `tools/kanban_tools.py` | `hermes-tools::builtin::kanban` | `VERIFIED` |
| `kanban` | `kanban_comment` | `tools/kanban_tools.py` | `hermes-tools::builtin::kanban` | `VERIFIED` |
| `kanban` | `kanban_link` | `tools/kanban_tools.py` | `hermes-tools::builtin::kanban` | `VERIFIED` |
| `kanban` | `kanban_attach` | `tools/kanban_tools.py` | `hermes-tools::builtin::kanban` | `VERIFIED` |
| `kanban` | `kanban_attach_url` | `tools/kanban_tools.py` | `hermes-tools::builtin::kanban` | `VERIFIED` |
| `kanban` | `kanban_attachments` | `tools/kanban_tools.py` | `hermes-tools::builtin::kanban` | `VERIFIED` |
| `kanban` | `kanban_schedule` | `tools/kanban_tools.py` | `hermes-tools::builtin::kanban` | `VERIFIED` |
| `project` / `onboarding` | `desktop_project`, `setup_beat` | `tools/project_tools.py`, `setup_beat_tool.py` | `hermes-tools::builtin::desktop` | `VERIFIED` |
| `desktop_ui` | `read_terminal` | `tools/read_terminal_tool.py` | `hermes-tools::builtin::desktop` | `VERIFIED` |
| `desktop_ui` | `close_terminal` | `tools/close_terminal_tool.py` | `hermes-tools::builtin::desktop` | `VERIFIED` |
| `desktop_ui` | `desktop_preview` | `tools/desktop_preview_tool.py` | `hermes-tools::builtin::desktop` | `VERIFIED` |
| `desktop_ui` | `drive_preview` | `tools/drive_preview_tool.py` | `hermes-tools::builtin::desktop` | `VERIFIED` |
| `desktop_ui` | `annotate_preview` | `tools/annotate_preview_tool.py` | `hermes-tools::builtin::desktop` | `VERIFIED` |
| `desktop_ui` | `read_window_below` | `tools/read_window_below_tool.py` | `hermes-tools::builtin::desktop` | `VERIFIED` |
| `desktop_ui` | `focus_pane` | `tools/focus_pane_tool.py` | `hermes-tools::builtin::desktop` | `VERIFIED` |
| `desktop_ui` | `react_to_message` | `tools/react_to_message_tool.py` | `hermes-tools::builtin::desktop` | `VERIFIED` |
| `desktop_ui` | `gui_tour` | `tools/gui_tour_tool.py` | `hermes-tools::builtin::desktop` | `VERIFIED` |
| `desktop_ui` | `show_tip` | `tools/show_tip_tool.py` | `hermes-tools::builtin::desktop` | `VERIFIED` |
| `desktop_ui` | `set_theme` | `tools/set_theme_tool.py` | `hermes-tools::builtin::desktop` | `VERIFIED` |
| *(bridge)* | `tool_search`, `tool_describe`, `tool_call` | `tools/deferral.py` | `hermes-tools::deferral` | `VERIFIED` |

---

## 7. CLI, TUI & ACP (`hermes-cli`)

| Python Source (`./reference/hermes-agent`) | Target Rust Crate / Module | Notes / Parity Contract | Status |
|---|---|---|---|
| `hermes_cli/main.py`, `_parser.py`, `subcommands/` (all 71 canonical subcommands + aliases) | `hermes-cli::cli`, `subcommands` | Full `clap` tree: `chat`, `model`, `moa`, `fallback`, `worktree`, `browser`, `secrets`, `egress`, `migrate`, `codex-runtime`, `gateway` (`proxy`), `lsp`, `setup`, `whatsapp`, `whatsapp-cloud`, `slack`, `send`, `login`, `logout`, `auth`, `status`, `pause` (`resume`), `cron`, `webhook`, `peer`, `portal`, `kanban`, `project`, `hooks`, `doctor`, `verify`, `security`, `approvals`, `dump`, `debug`, `backup`, `checkpoints`, `import`, `cloud`, `config`, `skin`, `console`, `pairing`, `skills`, `bundles`, `machines`, `plugins`, `curator`, `pets`, `clipboard`, `journey` (`learning`, `memory-graph`), `memory`, `tools`, `computer-use`, `mcp`, `connectors` (`connector-transfer`), `sessions`, `insights`, `usage`, `monitoring`, `vault`, `update`, `uninstall`, `acp`, `profile`, `completion`, `dashboard` (`serve`), `webapp`, `desktop` (`gui`), `logs`, `prompt-size` + global flags (`-p`, `-z`, `-m`, `--provider`, `--base-url`, `--reasoning`, `-t`, `-s`, `-r`, `-c`, `--yolo`, `--tui`, `--cli`) | `VERIFIED` |
| `hermes_cli/auth*.py` (Interactive OAuth) | `hermes-cli::oauth` | Nous Portal device code flow, PKCE S256 loopback callback server, AWS/Vertex/Azure exchange, atomic `auth.json` persistence | `VERIFIED` |
| `cli.py`, `hermes_cli/cli_*_mixin.py`, `ui-tui/` | `hermes-cli::tui` | Native `ratatui`/`crossterm` interactive TUI: 9 skins + OSC 11, multiline composer (Shift/Alt+Enter, history, `!cmd`/`{!cmd}`, slash autocomplete), `<think>` streaming preview, tool activity lane, subagent dock, Approval/Clarify/SessionResume modals, `--tui` / `--cli` flag wiring | `VERIFIED` |
| `hermes_cli/commands.py` (`COMMAND_REGISTRY` — all 87 slash commands + aliases) | `hermes-cli::slash` | `/start`, `/new` (`/reset`), `/topic`, `/clear`, `/redraw`, `/history`, `/save`, `/retry`, `/prompt` (`/compose`), `/undo`, `/rewind`, `/title`, `/handoff`, `/branch` (`/fork`), `/worktree`, `/compress` (`/compact`), `/rollback`, `/backup`, `/stop`, `/discard`, `/pause`, `/approve`, `/deny`, `/bg`, `/btw`, `/agents` (`/tasks`), `/journey` (`/learning`, `/memory-graph`), `/queue` (`/q`), `/steer` (`/s`), `/goal`, `/refine`, `/review`, `/loop`, `/plan`, `/moa`, `/status`, `/context`, `/whoami`, `/profile`, `/sethome`, `/resume`, `/config`, `/model`, `/personality`, `/statusbar`, `/timestamps`, `/diff`, `/verbose`, `/footer`, `/mute`, `/yolo`, `/approvals`, `/reasoning`, `/fast`, `/skin`, `/voice`, `/wake`, `/busy`, `/autoprune`, `/tools`, `/mcp`, `/toolsets`, `/skills`, `/memory`, `/bundles`, `/pet`, `/learn`, `/init`, `/cron`, `/suggestions`, `/blueprint`, `/curator`, `/kanban`, `/reload`, `/browser`, `/plugins`, `/help`, `/palette`, `/restart`, `/usage`, `/login`, `/billing`, `/insights`, `/platforms`, `/copy`, `/paste`, `/image`, `/update`, `/version` (`/v`), `/debug`, `/quit` (`/exit`) | `VERIFIED` |
| `hermes_cli/skin_engine.py` | `hermes-cli::skins` | All 9 built-in skins (`default`, `ares`, `mono`, `slate`, `daylight`, `warm-lightmode`, `poseidon`, `sisyphus`, `charizard`) + OSC 11 auto light-mode | `VERIFIED` |
| `tui_gateway/` | `hermes-cli::tui_gateway` | Authenticated WebSocket / JSON-RPC backend (`gateway.ready`, `session.*`, `approval.respond`, `GatewayDesktopUiBridge` forwarding all 11 `desktop_ui` tools) | `VERIFIED` |
| `acp_adapter/` | `hermes-cli::acp`, `bin/hermes-acp` | `hermes acp` / `hermes-acp` stdio JSON-RPC server (`initialize`, `session/new`, `session/prompt`, `session/cancel`; logs strictly to `stderr`, `stdout` 100% JSON-RPC) | `VERIFIED` |

---

## 8. Gateway, Messaging Adapters, Cron & Bots (`hermes-gateway`)

| Python Source (`./reference/hermes-agent`) | Target Rust Crate / Module | Notes / Parity Contract | Status |
|---|---|---|---|
| `gateway/run*.py`, `control_socket.py`, `status.py`, `session_identity.py` | `hermes-gateway::daemon`, `ipc` | `GatewayRunner`, Unix socket / native Windows named pipe IPC, token locks, profile multiplexing, two-stage message guard | `VERIFIED` |
| `gateway/session.py`, `authz_mixin.py`, `pairing.py` | `hermes-gateway::session`, `pairing` | `agent:<ns>:<platform>:<chat_type>[:<scope>][:<chat>][:<thread>][:<user>]`, allowlists, 8-char DM pairing (32-char alphabet, 1h TTL, lockout) | `VERIFIED` |
| `gateway/platforms/base.py`, `base_chunking.py`, `delivery.py` | `hermes-gateway::adapter`, `chunking`, `delivery` | `PlatformAdapter` trait, Markdown-aware chunking (fences, inline code, links, pipe tables, UTF-16 len for Telegram, `(1/N)`), delivery ledger | `VERIFIED` |
| `gateway/platforms/api_server.py` | `hermes-gateway::platforms::api_server` | HTTP API (`:8642`): `/health`, `/v1/models`, `/v1/chat/completions` (non-stream + SSE), `/v1/responses`, `/v1/runs` + SSE/steer/stop, `/api/sessions`, `X-Hermes-Session-*` wired to live `AIAgent` | `VERIFIED` |
| `gateway/platforms/webhook.py`, `msgraph_webhook.py`, `gateway/relay/` | `hermes-gateway::platforms::webhook`, `msgraph`, `relay` | Webhook server (`:8644`, HMAC GitHub/GitLab/Linear/Svix/GenericV2, replay dedup, coalesce), MS Graph (`:8646`), WebSocket `RelayAdapter` | `VERIFIED` |
| `plugins/platforms/telegram/` | `hermes-gateway::platforms::telegram` | Telegram Bot API long-poll `getUpdates`, `sendMessage` (UTF-16 4096 chunking, `message_thread_id`, `sendChatAction`, Markdown/HTML fallback; `TELEGRAM_BOT_TOKEN`) | `VERIFIED` |
| `plugins/platforms/discord/` | `hermes-gateway::platforms::discord` | Discord Gateway WebSocket v10 (HELLO/heartbeat/IDENTIFY/RESUME/`MESSAGE_CREATE`) + REST v10 `sendMessage` (2000-char chunking, threads/DMs, typing; `DISCORD_BOT_TOKEN`) | `VERIFIED` |
| `plugins/platforms/slack/` | `hermes-gateway::platforms::slack` | Slack Socket Mode WS (`apps.connections.open` + envelope `ack`) + Web API (`chat.postMessage`, `thread_ts`, `reactions.add`, `mrkdwn`; `SLACK_BOT_TOKEN`/`SLACK_APP_TOKEN`) | `VERIFIED` |
| `plugins/platforms/whatsapp_cloud/` | `hermes-gateway::platforms::whatsapp_cloud` | WhatsApp Cloud Meta webhook (`hub.challenge`, HMAC `X-Hub-Signature-256`) + Graph API `/{phone_number_id}/messages` (`WHATSAPP_CLOUD_ACCESS_TOKEN`/`PHONE_NUMBER_ID`/`APP_SECRET`/`VERIFY_TOKEN`) | `VERIFIED` |
| `plugins/platforms/signal/` | `hermes-gateway::platforms::signal` | Signal `signal-cli-rest-api` polling/WS receive & `/v2/send` DM/group (`SIGNAL_HTTP_URL`/`SIGNAL_ACCOUNT`) | `VERIFIED` |
| `plugins/platforms/matrix/` | `hermes-gateway::platforms::matrix` | Matrix Client-Server API `/_matrix/client/v3/sync` + `m.room.message` (`m.text` + `org.matrix.custom.html`; `MATRIX_HOMESERVER`/`MATRIX_ACCESS_TOKEN`) | `VERIFIED` |
| `plugins/platforms/mattermost/` | `hermes-gateway::platforms::mattermost` | Mattermost WS `/api/v4/websocket` (`authentication_challenge`, `posted`) + REST `/api/v4/posts` (`root_id` threading; `MATTERMOST_URL`/`MATTERMOST_TOKEN`) | `VERIFIED` |
| `plugins/platforms/email/` | `hermes-gateway::platforms::email` | Email IMAP fetch/parse + SMTP send (`In-Reply-To`/`References`, plain/HTML extraction; `EMAIL_ADDRESS`/`EMAIL_PASSWORD`/`EMAIL_IMAP_HOST`/`EMAIL_SMTP_HOST`) | `VERIFIED` |
| `plugins/platforms/sms/` | `hermes-gateway::platforms::sms` | SMS Twilio webhook (`X-Twilio-Signature` HMAC-SHA1 + TwiML) + REST Basic-Auth send (`TWILIO_ACCOUNT_SID`/`TWILIO_AUTH_TOKEN`/`TWILIO_PHONE_NUMBER`) | `VERIFIED` |
| `plugins/platforms/whatsapp/` | `hermes-gateway::platforms::whatsapp` | WhatsApp Baileys Node.js bridge supervisor (`kill_on_drop(true)`) + HTTP bridge RPC (`WHATSAPP_ENABLED`/`WHATSAPP_BRIDGE_URL`) | `VERIFIED` |
| `plugins/platforms/bluebubbles/` | `hermes-gateway::platforms::bluebubbles` | BlueBubbles iMessage webhook parser + REST `/api/v1/message/text` (`BLUEBUBBLES_SERVER_URL`/`BLUEBUBBLES_PASSWORD`) | `VERIFIED` |
| `plugins/platforms/teams/` | `hermes-gateway::platforms::teams` | Microsoft Teams Bot Framework activity parser, OAuth2 token fetch & Bot Connector reply (`TEAMS_CLIENT_ID`/`TEAMS_CLIENT_SECRET`/`TEAMS_TENANT_ID`) | `VERIFIED` |
| `plugins/platforms/google_chat/` | `hermes-gateway::platforms::google_chat` | Google Chat webhook/event parser & REST space/thread reply (`GOOGLE_CHAT_ACCESS_TOKEN`/`GOOGLE_CHAT_SERVICE_ACCOUNT_JSON`) | `VERIFIED` |
| `plugins/platforms/irc/` | `hermes-gateway::platforms::irc` | Native Rust TCP IRC protocol (`PASS`/`NICK`/`USER`/`JOIN`/`PING`/`PONG`/`PRIVMSG`, 512-byte splitting; `IRC_SERVER`/`IRC_CHANNEL`) | `VERIFIED` |
| `plugins/platforms/line/` | `hermes-gateway::platforms::line` | LINE Messaging API (`X-Line-Signature` HMAC-SHA256 + Reply/Push API; `LINE_CHANNEL_ACCESS_TOKEN`/`LINE_CHANNEL_SECRET`) | `VERIFIED` |
| `plugins/platforms/ntfy/` | `hermes-gateway::platforms::ntfy` | ntfy NDJSON/SSE subscribe parser & HTTP publish (`NTFY_TOPIC`/`NTFY_SERVER_URL`/`NTFY_TOKEN`) | `VERIFIED` |
| `plugins/platforms/a2a/` | `hermes-gateway::platforms::a2a` | Agent-to-Agent (A2A) `/.well-known/agent.json` Agent Card & JSON-RPC `tasks/send`/`tasks/get` (`A2A_ENDPOINT_URL`/`A2A_AGENT_NAME`) | `VERIFIED` |
| `plugins/platforms/buzz/` | `hermes-gateway::platforms::buzz` | Buzz event parser & relay publish (`BUZZ_PRIVATE_KEY`/`BUZZ_RELAY_URL`) | `VERIFIED` |
| `plugins/platforms/photon/` | `hermes-gateway::platforms::photon` | Photon event parser & HTTP publish (`PHOTON_PROJECT_ID`/`PHOTON_API_URL`/`PHOTON_TOKEN`) | `VERIFIED` |
| `plugins/platforms/raft/` | `hermes-gateway::platforms::raft` | Raft room event parser & HTTP send (`RAFT_PROFILE`/`RAFT_API_URL`/`RAFT_TOKEN`) | `VERIFIED` |
| `plugins/platforms/simplex/` | `hermes-gateway::platforms::simplex` | SimpleX Chat WebSocket CLI adapter (`corrId` correlation + `newChatItems` parser; `SIMPLEX_WS_URL`) | `VERIFIED` |
| `cron/` (72 modules) | `hermes-gateway::cron` | `jobs.json` (locked atomic `CronStore`), `executions.db`, `deliveries.db`, `notepad.db`, duration/every/5-field cron (`croner`)/ISO schedules, IANA tz (`chrono-tz`), grace/jitter, prompt (`AIAgent`)/script/monitor jobs, 60s ticker, inactivity watchdog, multi-target delivery | `VERIFIED` |
| `bots/` (20 modules) | `hermes-gateway::bots` | Bot Mode roster (`@handle`/`profile@conn`), DM chain anti-loop/hop-limit guard, cross-connection `bot_relay/` mailbox | `VERIFIED` |

---

## 9. Batch Runner & Trajectory Export (`hermes-batch`)

| Python Source (`./reference/hermes-agent`) | Target Rust Crate / Module | Notes / Parity Contract | Status |
|---|---|---|---|
| `toolset_distributions.py` | `hermes-batch::distributions` | All 17 probabilistic toolset distributions + `+`-grouped compounds (`browser+search`) + seeded deterministic RNG | `VERIFIED` |
| `batch_runner.py` | `hermes-batch::runner`, `bin/hermes-batch` | Parallel worker pool (`AIAgent`), exact CLI flags (`--dataset_file`, `--batch_size`, `--run_name`, `--distribution`, `--resume`, OpenRouter routing, reasoning effort), `batch_{N}.jsonl` + `fsync`, `checkpoint.json`, zero-reasoning tombstones, `trajectories.jsonl` (ShareGPT + redaction), `statistics.json` | `VERIFIED` |
| `trajectory_compressor.py` | `hermes-batch::compressor`, `bin/hermes-compress` | Async semaphore-bounded compression (`AuxiliaryLlm`), ShareGPT boundary snapping (never splits `<tool_call>`/`<tool_response>`), `compression_metrics.json`, exact CLI flags | `VERIFIED` |
