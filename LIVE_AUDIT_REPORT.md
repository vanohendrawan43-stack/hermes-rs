# Live Runtime Wiring Audit Report (`D:\hermes-rs` — 13 Crates)

> **Audit Mode:** Tahap 1 — Pure Read-Only Line-by-Line Forensic Inspection (0 code edits made).
> **Rule:** Any feature that only passes unit/integration tests in `tests/` but is not wired into the live binary entrypoints (`hermes`, `hermes-acp`, `hermes-batch`, `hermes-compress`) or live daemon runtime (`hermes gateway run`, `hermes dashboard`) is classified as **UNWIRED / BROKEN** regardless of prior `VERIFIED` tags.

---

## Executive Summary

| Severity | Count | Core Theme |
|---|---:|---|
| **CRITICAL** | **16** | Gateway has zero inbound loops for all 21 platforms; Gateway & Dashboard are disconnected processes with zero telemetry/approval producers; `default_agent_factory` is stripped down; `OPENAI_BASE_URL` & `.env` resolution bugs hijack provider/key/wire-mode; TUI blocks UI/Ctrl+C with zero live streaming & dead modals; 58/91 slash commands & 42/74 subcommands fall through to static stubs; `hermes auth`/`config` leak plaintext secrets; zero runtime `stderr`/tracing logs; `ModelRouter`, WASM plugins, `ext_embeddings`, and `ext_replay_traces` are never wired into live runs; `hermes-batch` attaches 0 tools. |
| **HIGH** | **15** | `CronRunner` has 0 adapters registered in `hermes gateway run`; Dashboard SPA lacks UI controls for Approvals/Skills/Cron mutations; silent error swallowing in cron ticker, MCP, budget accounting, API server, and `AuthStore::load`; hardcoded browser vault passphrase; `hermes replay --live-tools` passes `None`; `SkillCurator` & `ReviewSignals` unconsumed; `tui_gateway` & `VoiceSessionController` unwired; `TuiAction::RunShellEscape` & `/compress`/`/steer`/`/queue` are no-ops; `TcpEmailTransport::fetch_unseen_rfc822` is a stub. |
| **MEDIUM** | **7** | Dashboard SPA skips `r.ok` checks (`saveMemory` silently loses edits on 400/401); `#budgetCards` unpopulated; `es.onerror` mislabels non-auth disconnects; unused CLI flags (`--skills`, `--resume`, `--continue`); `hermes doctor` hides failure reasons; `hermes replay --compare` shares one provider transport; `hermes-os::TrayController` & `session_rules_*` only called in tests. |

---

## Track 1: "Isolated Islands" (Dead / Unwired Production Code)

Production entrypoints audited: `crates/hermes-cli/src/{main.rs, subcommands.rs, acp.rs, lib.rs, bin/hermes-acp.rs}` and `crates/hermes-batch/src/bin/{hermes-batch.rs, hermes-compress.rs}`.

| Severity | Crate | Unwired Module / Symbol | Exact File Path | Live Production Status |
|---|---|---|---|---|
| **CRITICAL** | `hermes-providers` | `ModelRouter` | `crates/hermes-providers/src/router.rs` | Only called in `hermes-core/tests/router_budget_fase10_tests.rs`. Never instantiated anywhere in `src/`. |
| **CRITICAL** | `hermes-providers` | `AuxiliaryClient` | `crates/hermes-providers/src/auxiliary.rs` | Only called in `tests/`. Every entrypoint passes `auxiliary: None` / `auxiliary_llm: None` (`main.rs:146,154,193`, `acp.rs:84,109`, `hermes-compress.rs:41`). |
| **CRITICAL** | `hermes-wasm` + `hermes-tools` | `register_wasm_plugins_from_dir`, `WasmPluginLoader::load_dir`, `WasmToolAdapter`, `WasmSandboxRuntime` | `crates/hermes-tools/src/builtin/mod.rs:253`, `crates/hermes-wasm/src/{adapter.rs, runtime.rs}` | Only called in `tests/`. `Commands::Plugins` (`subcommands.rs:791-822`) only lists manifests; WASM tools are never loaded into `ToolRegistry`. |
| **CRITICAL** | `hermes-memory` | `SemanticMemoryIndex::{index_message, backfill_session}`, `OpenAiCompatEmbeddingProvider` | `crates/hermes-memory/src/semantic.rs:265,443,477` | Only called in `tests/`. Nothing in production ever writes to `ext_embeddings` or uses `cfg.extensions.semantic`. |
| **CRITICAL** | `hermes-core` | `AIAgent::with_replay_recording(true)` | `crates/hermes-core/src/agent.rs:171` | Defaults to `false` (`agent.rs:129`); never enabled in `main.rs`, `acp.rs`, or `runner.rs`. `ext_replay_traces` is always empty in live runs. |
| **CRITICAL** | `hermes-gateway` | `TwoStageMessageGuard::admit_message`, `AllowlistPolicy`, `PairingStore`, `PlatformAdapter::send_typing` | `crates/hermes-gateway/src/{adapter.rs:87,172, session.rs:423, pairing.rs:61}` | Never called anywhere in `src/`. |
| **CRITICAL** | `hermes-dashboard` | `DashboardTelemetryHub::emit` (agent/tool/gateway producers), `DashboardApprovalQueue::enqueue` | `crates/hermes-dashboard/src/{telemetry.rs, approvals.rs}` | Only called in `tests/` (and internal `approvals.rs`). Live SSE waterfall & Approvals queue receive 0 events. |
| **CRITICAL** | `hermes-cli` | `TuiGatewayServer`, `GatewayDesktopUiBridge` | `crates/hermes-cli/src/tui_gateway.rs:236,294` | Never instantiated or started by `main.rs` or `subcommands.rs`; `desktop_bridge: None` (`main.rs:176`). |
| **HIGH** | `hermes-memory` | `SkillCurator`, `MemoryProvider` | `crates/hermes-memory/src/{curator.rs:94, provider.rs}` | Only called in `hermes-memory/tests/memory_golden_tests.rs`. |
| **HIGH** | `hermes-sandbox` | `DockerBackend`, `ModalBackend`, `SshBackend`, `DaytonaBackend`, `DeviceBackend`, `VercelSandboxBackend` | `crates/hermes-sandbox/src/{docker,modal,ssh,daytona,device,vercel}.rs` | Only called in `tests/`. `main.rs:103` & `acp.rs:71` hardcode `LocalBackend::new(&cwd)` and ignore `cfg.terminal.backend`. |
| **HIGH** | `hermes-voice` | `VoiceSessionController`, `VadSegmenter`, `WakeWordDetector`, `CliWhisperSttEngine`, `PiperCliTtsEngine` | `crates/hermes-voice/src/{session,vad,stt,tts}.rs` | Only called in `tests/`. `Commands::Voice` (`subcommands.rs:651-730`) only calls `HttpSttEngine`/`HttpTtsEngine`/`decode_wav_pcm16`. |
| **HIGH** | `hermes-gateway` | `WebhookServerHandle`, `MsGraphServerHandle`, `RelayAdapter`, `bots/mod.rs` | `crates/hermes-gateway/src/{platforms/webhook.rs, platforms/msgraph.rs, platforms/relay.rs, bots/mod.rs}` | Never started by `Commands::Gateway` (`subcommands.rs:316-360`) or `Commands::Webhook`. |
| **HIGH** | `hermes-providers` | `CredentialPool` (`auth.rs`), `auto_detect_provider` | `crates/hermes-providers/src/{auth.rs, registry.rs:568}` | Never called by `build_transport`. |
| **HIGH** | `hermes-types` | `SecretStore` (`FileSecretStore`, `KeyringSecretStore`), `RedactingFormatter` / `init_logging` | `crates/hermes-types/src/{secrets.rs, redaction.rs}` | Never initialized or wired in `main.rs` or `subcommands.rs`. |
| **MEDIUM** | `hermes-os` | `TrayController`, `HeadlessTrayBackend` | `crates/hermes-os/src/tray.rs` | Only called in `tests/`. (`ProcessSandboxGuard` IS wired in `local.rs:124`, though ignoring `cfg.extensions.os`.) |
| **MEDIUM** | `hermes-core` | `HookRunner`, `with_fallback_transport`, `rewind_to_checkpoint` | `crates/hermes-core/src/{hooks.rs, agent.rs:156,198}` | Never called from production binaries. |

---

## Track 2: Gateway Live Inbound → `AIAgent` → Outbound (`hermes gateway run`)

### [CRITICAL] 2.1 Zero Inbound Message Loops in `GatewayRunner` or Any of the 21 Platform Adapters
- **`crates/hermes-gateway/src/adapter.rs:64-92`**: `PlatformAdapter` trait only defines `connect()`, `disconnect()`, `send()`, `send_typing()`, and `chunk_message()`. It has **no** inbound receive/stream/callback method.
- **`crates/hermes-gateway/src/daemon.rs:109-123`**: `GatewayRunner::start()` only starts `ControlIpcServer` and calls `adapter.connect().await?` in a loop. It holds no `GatewayAgentFactory`, no `SessionDb`, no `AllowlistPolicy`, no `PairingStore`, and spawns **zero** inbound loops.
- **Per-Adapter Verification (all 21 adapters in `crates/hermes-gateway/src/platforms/`):**
  - **Telegram** (`telegram.rs:59,197-208`): `connect()` only calls `GET /getMe`; `poll_updates()` is never called in `src/`.
  - **Discord** (`discord.rs:78,208-221`): `connect()` only calls `GET /users/@me`; `receive_gateway_events()` is never called in `src/`.
  - **Slack** (`slack.rs:86,200-214`): `connect()` only calls `POST /auth.test`; `receive_socket_mode_events()` is never called in `src/`.
  - **Signal** (`signal.rs:44,116-118`), **Matrix** (`matrix.rs:49,144-146`), **Mattermost** (`mattermost.rs:67,152-154`), **ntfy** (`ntfy.rs:92,117-119`), **WhatsApp Baileys** (`whatsapp.rs:124,152-155`), **IRC** (`irc.rs:149,212-229` — never answers `PING`!), **SimpleX** (`simplex.rs:53,133-141`): `connect()` either returns `Ok(())` or opens a socket without spawning any read/poll loop.
  - **Email** (`email.rs:84-103,234,254-256`): `connect()` is no-op, `poll_inbox()` is never called, and `TcpEmailTransport::fetch_unseen_rfc822()` (`email.rs:84-103`) logs in, selects `INBOX`, logs out, and **always returns `Ok(Vec::new())`** (**HIGH**).
  - **Webhook-based adapters** — **WhatsApp Cloud** (`whatsapp_cloud.rs:108,171`), **SMS/Twilio** (`sms.rs:188,219`), **BlueBubbles** (`bluebubbles.rs:43,112`), **Teams** (`teams.rs:95,147`), **Google Chat** (`google_chat.rs:51,108`), **LINE** (`line.rs:70,134`), **A2A** (`a2a.rs:112`), **Buzz** (`buzz.rs:46,79`), **Photon** (`photon.rs:47,82`), **Raft** (`raft.rs:47,82`): `connect()` is a no-op and no HTTP webhook listener is mounted to route inbound requests to them.

### [CRITICAL] 2.2 Inbound Guard, Authz/Pairing, Session Persistence, Typing & Dispatch Completely Unwired
- `TwoStageMessageGuard::admit_message()` (`adapter.rs:172`), `AllowlistPolicy` (`session.rs:423`), `PairingStore` (`pairing.rs:61`), and `send_typing()` (`adapter.rs:87`) are **never called anywhere in `src/`**.
- No inbound pipeline exists to convert platform messages → `SessionKey` → `SessionDb` → `AIAgent::run_conversation()` → `adapter.send()`.

### [CRITICAL] 2.3 `CronRunner` Has Zero Platform Adapters Registered in `hermes gateway run`
- **`crates/hermes-cli/src/subcommands.rs:320-329`**:
  ```rust
  let runner = GatewayRunner::new(paths.home(), "default");
  for adapter in build_configured_all_adapters() {
      runner.register_adapter("default", adapter);
  }
  let endpoint = runner.start().await?;
  let cron = std::sync::Arc::new(CronRunner::new(
      paths.cron_dir(),
      crate::acp::default_agent_factory(),
  )?);
  ```
- `cron.register_adapter(...)` (`cron/runner.rs:80-82`) is **never called**. Every cron job targeting `telegram:...`, `discord:...`, `slack:...`, etc. will fail in `deliver_output()` (`cron/runner.rs:384-391`) with `"adapter not registered"`.

---

## Track 3: Unified Runtime — Gateway + Dashboard + Telemetry + API Server

### [CRITICAL] 3.1 `hermes gateway run` and `hermes dashboard` Are Disconnected Processes
- **`crates/hermes-cli/src/subcommands.rs:316-360`** (`Commands::Gateway`): Starts `GatewayRunner` + `CronRunner` only; does NOT create `DashboardState` or start `ApiServerHandle`.
- **`crates/hermes-cli/src/subcommands.rs:361-418`** (`Commands::Dashboard`): Starts `ApiServerHandle` + isolated in-memory `DashboardState` only; does NOT start `GatewayRunner`, platform adapters, or `CronRunner`.
- Running both spawns two separate processes with isolated memory — events in `gateway` can never appear on `/dashboard`.

### [CRITICAL] 3.2 Zero Producers for `DashboardTelemetryHub` and `DashboardApprovalQueue`
- Workspace-wide grep confirms nothing in `AIAgent`, `loop_runner.rs`, `ToolRegistry`, `GatewayRunner`, `CronRunner`, or `api_server.rs` ever calls `telemetry.emit(...)` or `approvals.enqueue(...)`.
- Therefore `GET /api/dashboard/events` only streams `: connected` and `: keepalive`, and `GET /api/dashboard/approvals` always returns `pending: []`.

### [HIGH / MEDIUM] 3.3 Dashboard SPA (`crates/hermes-dashboard/assets/index.html`) Missing UI Controls & Error Handling
- **[HIGH]** `index.html:66-69,110-113` (`Skills Editor`): Read-only `<pre id="skillsList">`; no form/button calling `PUT /api/dashboard/skills` (implemented at `hermes-dashboard/src/lib.rs:234-269`).
- **[HIGH]** `index.html:70-75,114-117` (`Cron`): Read-only `<pre id="cronList">`; no UI controls calling `POST` / `DELETE /api/dashboard/cron` (`lib.rs:282-350`).
- **[HIGH]** `index.html:73-74,118-122` (`Pending Approvals`): Dumps raw JSON into `<div id="approvalsList">`; no Approve/Deny buttons calling `POST /api/dashboard/approvals` (`lib.rs:359-376`; `.btn-danger` CSS at `:26` is unused).
- **[MEDIUM]** `index.html:105-109` (`saveMemory()`): Never checks `r.ok` and immediately calls `loadMemory()`, silently discarding user edits on HTTP 400 (threat scan block) or 401.
- **[MEDIUM]** `index.html:55,94-98`: `#budgetCards` div is never populated; none of `loadBudget`/`loadMemory`/`loadSkills`/`loadCron`/`loadApprovals` check `r.ok`.
- **[MEDIUM]** `index.html:144`: `es.onerror` prints `'token required'` whenever `tok` is empty, even if server auth is disabled and the connection simply dropped.

---

## Track 4: Agent Assembly Comparison (`main.rs` vs `acp.rs` vs `replay.rs` vs `hermes-batch`)

| Subsystem | `main.rs` (`run_cli`) | `acp.rs::default_agent_factory` (`acp`, `gateway`, `api_server`, `cron`, `tui_gateway`) | `replay.rs` (`replay_from_turn`) | `hermes-batch` (`default_batch_agent_factory`) |
|---|---|---|---|---|
| **60 Built-in Tools** | YES (`main.rs:135-179`) | **NO — 16 core only** (`acp.rs:73-89`) | **NO** (`StubbedTools` or `None` at `subcommands.rs:463,489`) | **NO — 0 tools** (`runner.rs:306-318`) |
| **`McpManager`** | YES (`main.rs:182-191`) | **NO** | **NO** | **NO** |
| **`WasmPluginLoader`** | **NO** | **NO** | **NO** | **NO** |
| **`FileCronStore`** | YES (`main.rs:155-157`) | **NO** | **NO** | **NO** |
| **`HermesApprovalGate`** | YES (`main.rs:105-112`) | **NO** (`approval_gate: None`, `acp.rs:82` — unprotected!) | **NO** | **NO** |
| **`LocalSubagentRunner`** | YES (`main.rs:128-134`) | **NO** (`acp.rs:83`) | **NO** | **NO** |
| **`MemoryStore`** | YES (`main.rs:73-79`) | YES (`acp.rs:62-69`) | **NO** | **NO** |
| **`Skills` (L0 index)** | YES (`main.rs:81-101`) | **NO** (`skill_roots: Vec::new()`, `acp.rs:79`) | **NO** | **NO** |
| **`SessionDb`** | YES (`main.rs:69-72`) | YES (`acp.rs:50-61`) | Read-only (not attached) | **NO** |
| **`BudgetGuard`** | YES (`main.rs:199-204`) | **NO** | **NO** | **NO** |
| **`ModelRouter`** | **NO** | **NO** | **NO** | **NO** |
| **`SemanticMemoryIndex`** | Default hash only (`session_search.rs:24-30`), 0 writes | Default hash only, 0 writes | **NO** | **NO** |
| **`with_replay_recording`** | **NO** (`false`) | **NO** (`false`) | **NO** | **NO** |

- **[CRITICAL] 4.1 `acp.rs::default_agent_factory` (`acp.rs:40-115`)** is reused by Gateway, Cron, API Server, and ACP, yet hardcodes `platform: "acp"` & `enabled_toolsets: ["hermes-acp"]`, omits 44 extended tools, `McpManager`, `WasmPluginLoader`, `HermesApprovalGate`, `LocalSubagentRunner`, `Skills`, `BudgetGuard`, `ModelRouter`, and `with_replay_recording`.
- **[CRITICAL] 4.2 `hermes-batch` (`crates/hermes-batch/src/runner.rs:280-320`)** samples toolsets from the 17 distributions (`runner.rs:413`) but never attaches a `ToolDispatcher` to `AIAgent`!

---

## Track 5: `.env`, `config.yaml` & Provider Override (`OPENAI_BASE_URL` / 9Router / Ollama)

### [CRITICAL] 5.1 `$HERMES_HOME/.env` Is Never Loaded for Non-Chat Subcommands
- **`crates/hermes-cli/src/main.rs:39-49`**: `execute_subcommand` runs at line 43 and returns at line 46 **before** `load_dotenv_file(&paths.env_path())` at line 49.
- Consequently, `Commands::Gateway` (`subcommands.rs:316-360` — calls `build_configured_all_adapters()` reading `std::env::var`), `Commands::Dashboard` (`subcommands.rs:391` — reads `API_SERVER_KEY` via `std::env::var` → **fail-open unauthenticated dashboard!**), `Commands::Voice` (`subcommands.rs:685,706` — `OPENAI_API_KEY`), and `Commands::Login` (`subcommands.rs:182`) all ignore `$HERMES_HOME/.env`!

### [CRITICAL] 5.2 Four Provider/URL/Key Resolution Bugs in `build_transport` (`crates/hermes-cli/src/lib.rs:28-119`)
1. **`OPENAI_BASE_URL` in `.env` ignored (`lib.rs:44-49`)**: Only checks `std::env::var("OPENAI_BASE_URL")`, never `dotenv.get("OPENAI_BASE_URL")`.
2. **Wrong API key sent to `OPENAI_BASE_URL` (`lib.rs:66-74`)**: Checks `profile.env_vars` and `OPENROUTER_API_KEY` **before** `OPENAI_API_KEY`. When `OPENAI_BASE_URL=http://127.0.0.1:20128/v1` (9Router) + `OPENAI_API_KEY=...` are set while `config.yaml` has default `provider: openrouter` (with `OPENROUTER_API_KEY` present), `OPENROUTER_API_KEY` is sent to 9Router instead of `OPENAI_API_KEY`.
3. **Wrong wire `api_mode` when `OPENAI_BASE_URL` overrides non-OpenAI provider (`lib.rs:76`)**: `api_mode` stays `AnthropicMessages`/`CodexResponses`/`BedrockConverse` instead of switching to `ApiMode::ChatCompletions` when `OPENAI_BASE_URL` is set.
4. **Default `cfg.model.base_url` hijacks `model.provider` in `config.yaml` (`config.rs:248`, `lib.rs:51-55`)**: `ModelConfig::default_base_url()` defaults to `"https://openrouter.ai/api/v1"`. Setting `model.provider: anthropic` (or `ollama`/`deepseek`) in `config.yaml` without also setting `model.base_url` sends requests to OpenRouter's URL instead of `profile.base_url`!
- **[HIGH] 5.3** `AuthStore` (`auth.json`) and custom `cfg.providers` entries are never consulted by `build_transport`.

---

## Track 6: Interactive TUI (`hermes --tui`) & All 91 Slash Commands (`slash.rs`)

### [CRITICAL] 6.1 TUI Blocks Event Loop & Breaks Ctrl+C (`crates/hermes-cli/src/tui/mod.rs:468-534`)
- `agent.run_conversation(&prompt).await` (`tui/mod.rs:503`) runs inline inside the main render/key loop, freezing UI redraws, scrolling, and `event::poll`. Because `enable_raw_mode()` (`tui/mod.rs:457`) disables OS `SIGINT`, **Ctrl+C cannot interrupt a running turn in TUI mode**.

### [CRITICAL] 6.2 Zero Live Token Streaming & Dead UI Panels/Modals
- `AIAgent::run_conversation` has no event/stream channel; `tui/mod.rs:505-506` pushes the entire `outcome.final_text` only after completion.
- `app.tool_lane` (`tui/mod.rs:189`), `app.subagent_dock` (`tui/mod.rs:190`), and `app.modal` (`tui/mod.rs:191`) are **never populated** at runtime; `TuiAction::ModalDecision` (`tui/mod.rs:529`) is silently dropped into `_ => {}`.
- **[HIGH]** `TuiAction::RunShellEscape` (`tui/mod.rs:522-528`) only appends `"$ <cmd>"` to transcript without executing any command.
- **[HIGH]** `SlashOutcome::{CompactNow, UndoTurns, StopTurn}` all fall into `_ => {}` (`tui/mod.rs:529`) in TUI mode; `reasoning_effort` and `yolo` are never synced in TUI.

### [CRITICAL] 6.3 58 of 91 Slash Commands Are Static Stubs (`crates/hermes-cli/src/slash.rs:919-922`)
- **Only 9 commands** mutate real runtime state (`/quit`, `/new`, `/clear`, `/undo`, `/stop`, `/model`, `/reasoning`, `/yolo` [bug: cannot turn OFF at `main.rs:341-343`], `/skin` [TUI only]).
- **1 explicit no-op**: `/compress` (`main.rs:320-323` only prints `"Context compaction requested."` without calling `ContextCompressor`).
- **7 local-state-only commands** (never read by `AIAgent`/REPL/TUI): `/statusbar`, `/timestamps`, `/mute`, `/pause`, `/verbose`, `/queue`, `/steer` (never calls `agent.interrupts.steer()`!).
- **5 static hint commands**: `/usage`, `/branch`, `/rewind`, `/voice`, `/wake`.
- **58 catch-all `_ =>` stubs** (`slash.rs:919-922`): `start`, `topic`, `redraw`, `history`, `save`, `retry`, `prompt`, `title`, `handoff`, `worktree`, `rollback`, `backup`, `discard`, `approve`, `deny`, `bg`, `agents`, `journey`, `goal`, `loop`, `moa`, `profile`, `sethome`, `resume`, `config`, `personality`, `diff`, `footer`, `approvals`, `fast`, `busy`, `autoprune`, `mcp`, `toolsets`, `skills`, `memory`, `bundles`, `pet`, `init`, `cron`, `suggestions`, `blueprint`, `curator`, `kanban`, `reload`, `browser`, `plugins`, `palette`, `restart`, `login`, `billing`, `insights`, `platforms`, `copy`, `paste`, `image`, `update`, `debug`.

---

## Track 7: All 74 CLI Subcommands (`crates/hermes-cli/src/subcommands.rs`)

- **15 (20%) 100% Operational:** `chat`, `status`, `doctor`, `model`, `skin`, `logout`, `cron`, `gateway` *(wiring gaps noted in Track 2/3)*, `dashboard` *(wiring gaps noted in Track 3)*, `approvals`, `logs`, `pause`, `voice`, `service`, `acp`.
- **17 (23%) Partial:** `config` (only 5 `set` keys), `auth` (only `list`/`add`/`remove`), `login` (`--device-code` never polls/saves token), `sessions` (only `list`/`search`), `memory` (only dump/`add`), `skills` (lists names only), `tools` (static core list only), `mcp` (lists keys only), `replay` (`--live-tools` passes `None`), `kanban` (read-only raw JSON), `profile` (`create`/list only), `usage`/`insights` (same handler, no breakdown/reset), `completion` (2 comment lines only), `prompt-size` (memory only), `backup` (`config.yaml` only), `plugins` (lists manifests only).
- **42 (57%) Static Fallthrough Stubs (`other =>` at `subcommands.rs:827-837` — CRITICAL):** `moa`, `fallback`, `worktree`, `browser`, `secrets`, `egress`, `migrate`, `codex-runtime`, `lsp`, `setup`, `whatsapp`, `whatsapp-cloud`, `slack`, `send`, `webhook`, `peer`, `portal`, `project`, `hooks`, `verify`, `security`, `dump`, `debug`, `checkpoints`, `import`, `cloud`, `console`, `pairing`, `bundles`, `machines`, `curator`, `pets`, `clipboard`, `journey`, `computer-use`, `connectors`, `monitoring`, `vault`, `update`, `uninstall`, `webapp`, `desktop`.

---

## Track 8: Hybrid Semantic Memory, Curator & Replay Trace Recording

- **[CRITICAL] 8.1 Auto-indexing into `ext_embeddings` is unwired**: `AIAgent::push_and_persist` (`agent.rs:190-196`) never checks `cfg.extensions.semantic.enabled` or calls `SemanticMemoryIndex::index_message`. In production, `ext_embeddings` stays empty forever.
- **[HIGH] 8.2 `SessionSearchTool` ignores `cfg.extensions.semantic`**: `register_core_tools` (`builtin/mod.rs:138`) calls `SessionSearchTool::new` which hardcodes `LocalHashEmbeddingProvider::default()` and never wires `OpenAiCompatEmbeddingProvider`.
- **[HIGH] 8.3 `SkillCurator` & `ReviewSignals` unconsumed**: `TurnOutcome.{should_review_memory, should_review_skill}` (`loop_runner.rs:351-352`) are computed but ignored by every caller; `SkillCurator` is never invoked in production.
- **[CRITICAL] 8.4 `with_replay_recording(true)` is never enabled**: `Commands::Replay` (`subcommands.rs:419-501`) DOES invoke real `replay_from_turn` / `run_ab_eval`, but because no live entrypoint enables `with_replay_recording(true)`, `ext_replay_traces` is always empty, and `--live-tools` passes `live_tool_dispatcher: None` (`subcommands.rs:463,489`).

---

## Track 9: Security, Error Observability & Silent Failures in Production

### [CRITICAL] 9.1 Plaintext Secret Leakage
- **`crates/hermes-cli/src/subcommands.rs:140-143`** (`hermes auth` / `auth status`): Serializes `AuthStore` with raw `access_token` & `refresh_token` directly to `stdout`.
- **`crates/hermes-cli/src/subcommands.rs:110`** (`hermes config`): Serializes `HermesConfig` with plaintext `model.api_key`, `default_headers`, `extra_headers`, `mcp_servers.*.bearer_token`/`env`/`client_key` directly to `stdout`.
- **`crates/hermes-gateway/src/platforms/telegram.rs:54-56,71,176,203,280`** & **`bluebubbles.rs:125,140`**: Formatting `reqwest::Error` exposes full URLs containing `/bot<TELEGRAM_BOT_TOKEN>/` and `?password=<BLUEBUBBLES_PASSWORD>`.

### [CRITICAL] 9.2 Zero Runtime Logging / `stderr` Observability for `systemd`/`journalctl`
- Zero `tracing::*` / `log::*` calls across the entire workspace; zero `eprintln!` calls in `hermes-gateway`, `hermes-dashboard`, `hermes-core`, `hermes-tools`, or `subcommands.rs`. Operators running under `systemd`/`journalctl` see zero error diagnostics.

### [HIGH] 9.3 Silent Error Swallowing & Hardcoded Secrets
- **Cron ticker** (`cron/runner.rs:519`): `let _ = runner.run_tick(Utc::now()).await;` + 12 `let _ = ...` calls swallowing DB/delivery writes.
- **MCP startup** (`main.rs:191-194`): Silently drops failed MCP server connections/registrations.
- **Budget guardrails** (`main.rs:204-208`, `loop_runner.rs:165,168`): Silently fails open if `BudgetGuard::new` or `record_usage` errors.
- **API server** (`api_server.rs:190,458,524`): Silently discards request parse errors and session init errors (`"session init failed"`).
- **Hardcoded passphrase** (`main.rs:171`): `browser_vault_passphrase: "hermes-local-vault"`.
- **Silent wipe risk** (`oauth.rs:58-63`): `AuthStore::load` returns empty default on read/parse error, risking silent overwrite on next `auth add`.

---

## Track 10: Honest Reconciliation of `PARITY_MATRIX.md` & `EXTENSIONS_ROADMAP.md`

Items that should be downgraded from `VERIFIED` to **`PARTIAL_WIRING`** until Tahap 2 completes live runtime wiring:

1. **`PARITY_MATRIX.md`:**
   - `hermes-types::redaction`, `logging` (never initialized in `main.rs`; `hermes auth`/`config` leak secrets)
   - `hermes-cli::cli`, `subcommands` (42/74 subcommands hit static fallthrough stub)
   - `hermes-cli::slash` (58/91 slash commands hit `_ =>` stub; `/compress`/`/steer`/`/queue` inert)
   - `hermes-cli::tui`, `tui_gateway` (blocking non-streaming TUI; dead tool lane/subagent dock/modals; `tui_gateway` unwired)
   - `hermes-gateway::daemon`, `ipc`, `cron`, `webhook`, `msgraph`, `relay`, and **all 21 Platform Adapters** (zero live inbound loops; `CronRunner` has 0 adapters registered; `TwoStageMessageGuard`/`AllowlistPolicy`/`PairingStore` unwired)
   - `hermes-batch::runner` (0 tools attached to batch `AIAgent`)
2. **`EXTENSIONS_ROADMAP.md`:**
   - **Fase 10** (`ModelRouter` unwired; `BudgetGuard` only wired in `main.rs`, not `default_agent_factory`)
   - **Fase 11** (`DashboardTelemetryHub` & `DashboardApprovalQueue` have 0 live producers; separate process from `gateway`; SPA missing Skills/Cron/Approvals write controls)
   - **Fase 12** (`with_replay_recording(true)` never enabled in production; `--live-tools` passes `None`)
   - **Fase 13** (auto-indexing to `ext_embeddings` & `OpenAiCompatEmbeddingProvider` unwired)
   - **Fase 14** (`register_wasm_plugins_from_dir` never called in live entrypoints)
   - **Fase 16** (`VoiceSessionController` / VAD / Wake-Word / Barge-In never wired into CLI/gateway)
   - *(Fase 15 `hermes-os` & Fase 17 packaging/CI remain `VERIFIED`.)*

---

## Wave 2A Remediation Status (COMPLETED & VERIFIED — 105/105 Tests)

- **[DONE] P0 — `.env` Loading & 4 `build_transport` Bugs:** `merged_env_map` + `lookup_env_key` wired across `main.rs`, `gateway`, `dashboard`, `voice`, and `agent_factory.rs`. `OPENAI_BASE_URL` (env/`.env`) now prioritizes `OPENAI_API_KEY` + auto `ApiMode::ChatCompletions`; `ModelConfig::explicit_base_url()` prevents OpenRouter default hijacking; `AuthStore` & custom `cfg.providers` consulted.
- **[DONE] P0 — Security, Secret Redaction & `stderr` Logging:** `hermes auth` & `hermes config` redact all secrets via `Redactor::redact_json_secrets`; Telegram `/bot<TOKEN>/` and BlueBubbles `?password=` errors sanitized via `sanitize_error_text`; structured `log_stderr` added across `cli`, `gateway`, `cron`, `core`, `mcp`, `budget`, `semantic`; hardcoded `"hermes-local-vault"` replaced with `$HERMES_HOME/.vault_key`; `AuthStore::load_strict` prevents corrupt-file wipe.
- **[DONE] P0 — Unified Production Agent Builder (`agent_factory.rs`):** Wires all 60 built-in tools, `McpManager`, `register_wasm_plugins_from_dir`, `FileCronStore`, `HermesApprovalGate` + `DashboardApprovalPrompter`, `LocalSubagentRunner`, `MemoryStore`, 3-tier `Skills`, `SessionDb`, `BudgetGuard`, `ModelRouter`, `AuxiliaryClient`, `SemanticMemoryIndex` (auto-backfill + `OpenAiCompatEmbeddingProvider`), `with_replay_recording(true)`, and `TelemetrySink` across `chat`, `gateway`, `api_server`, `cron`, and `acp`.
- **[DONE] P0 — Gateway Live Inbound Engine (All 21 Platforms) & `CronRunner` Wiring:** `GatewayRunner` now spawns live polling/WS/TCP loops + `/webhooks/<platform>` HTTP routes through `TwoStageMessageGuard` → `AllowlistPolicy`/`PairingStore` → `SessionKey` → `send_typing()` → `AIAgent::run_conversation()` → `adapter.send()` (plus safe error replies), and registers all active adapters onto `CronRunner::register_adapter(...)`. `TcpEmailTransport::fetch_unseen_rfc822` implements real IMAP `SEARCH UNSEEN` / `FETCH RFC822`.
- **[DONE] P0 — Unified Runtime (`hermes gateway run` + Embedded Dashboard) & SPA Controls:** `hermes gateway run` runs one unified process sharing a single `DashboardTelemetryHub` & `DashboardApprovalQueue` (`--dashboard-port`, `--no-dashboard`); `index.html` now includes Approve/Deny buttons, Skills Editor `PUT`, Cron Create/Delete `POST`/`DELETE`, `#budgetCards`, `r.ok` error banners, and fixed `es.onerror`.
- **[DEFERRED TO WAVE 2C]:** Remaining 42 non-P0 CLI subcommands, `hermes-batch` toolset wiring, `hermes replay --live-tools`, and live microphone `VoiceSessionController` daemon.

---

## Wave 2B Remediation Status (COMPLETED & VERIFIED — 109/109 Tests)

- **[DONE] P1 — Live `TurnEvent` Streaming from `AIAgent` (`hermes-providers` + `hermes-core`):** Added `collect_stream_with_observer`, `TurnEvent::{TextDelta, ThinkingDelta, ToolStarted, ToolFinished, SubagentUpdate, TurnFinished, TurnError}`, and `AIAgent::compact_now()`. `loop_runner.rs` streams every provider token and tool lifecycle event in real time over `mpsc::UnboundedSender<TurnEvent>`.
- **[DONE] P1 — Fully Async Non-Blocking `hermes --tui` (`crates/hermes-cli/src/tui/`):** Moved `agent.run_conversation` into a background `tokio::spawn` task; TUI renders tokens and `<think>` live, stays scrollable, interrupts instantly on `Ctrl+C` (`InterruptController::interrupt`), populates `tool_lane` and `subagent_dock`, resolves `Approval`/`Clarify`/`SessionResume` modals via `TuiApprovalPrompter` + `oneshot`, executes `!cmd`/`{!cmd}` via `LocalBackend` + `Redactor`, auto-drains `queued_prompts`, respects `/statusbar`/`/timestamps`, and syncs `/yolo` ON and OFF.
- **[DONE] P1 — All 91 Slash Commands Explicit & Runtime-Backed (`crates/hermes-cli/src/slash.rs` & `main.rs`):** Eliminated the generic `_ =>` catch-all stub across all 91 canonical commands and implemented `apply_slash_runtime` wired to live `AIAgent::compact_now`, `InterruptController::steer`, `HermesApprovalGate`, `SessionDb`, `MemoryStore`, `Skills`, `FileCronStore`, `BudgetGuard`, `ReplayStore`, `WasmPluginLoader`, and `git status`.
- **[DONE] P1 — `TuiGatewayServer` Live Per-Token Streaming & `GatewayDesktopUiBridge` Wiring (`crates/hermes-cli/src/tui_gateway.rs`, `agent_factory.rs`, `subcommands.rs`):** Moved WebSocket RPC dispatch onto `tokio::spawn` with reply channel so `turn.delta`/`turn.thinking`/`tool.*`/`subagent.update` stream live per token and `session.cancel`/`steer` never block; wired `TuiGatewayServer` + `GatewayDesktopUiBridge` into `hermes desktop`, `hermes webapp`, and `hermes gateway run --tui-gateway-port`, plus `DashboardApprovalQueue` resolution on `approval.respond`.
- **[VERIFIED]:** `crates/hermes-cli/tests/wave2b_tui_slash_tests.rs` (4 live runtime-wiring tests) + full workspace `109/109` tests, `clippy --all-targets -D warnings`, and `cargo fmt --check`.

---

## Wave 2C Remediation Status (COMPLETED & VERIFIED — 114/114 Tests, 0 `PARTIAL_WIRING`)

- **[DONE] Exhaustive CLI Subcommands & Global Flags (`crates/hermes-cli/src/{main.rs, subcommands.rs}`):** Eliminated the generic `other =>` catch-all stub across all 74 `Commands` variants. Wired `pairing` (`PairingStore`), `secrets` (`LocalSecretStore` with `SecretLevel::Agent` + default redaction / `--reveal`), `webhook` (`WebhookServerHandle`), `send` (configured platform adapters), `checkpoints`, `curator` (`SkillCurator`), `console` (`TrayController`), `import` (`validate_import_payload`), `worktree`, `completion` (`bash`/`zsh`/`fish`/`powershell`), `doctor` (real error reasons + `.env` + transport checks), `replay --live-tools` (real `ToolDispatcher`) & `--compare` (per-model provider inference), plus `--resume` / `--continue` (`hydrate_session_messages`) and `--skills` filter in `main.rs`.
- **[DONE] Gateway `WebhookServerHandle`, `MsGraphServerHandle`, `RelayAdapter` & `BotChainGuard`:** Wired into `hermes gateway run` lifecycle (`--webhook-port`, `--msgraph-port`, `RELAY_URL`, `--tray`) and `InboundRuntime::dispatch_event` (anti-loop suppression for `[no reply needed]` from `bot:*` / roster bots).
- **[DONE] `hermes-batch` & `hermes-compress`:** `default_batch_agent_factory()` now attaches a real `ToolRegistry` (`register_all_builtin_tools`) + `AuxiliaryClient` + isolated batch `SessionDb` matching sampled `toolset_distributions`; `hermes-compress` builds a real `AuxiliaryClient` when API credentials are present.
- **[DONE] Remaining Extensions & Production Subsystems:** `agent_factory.rs` selects `TerminalBackend` from `cfg.terminal.backend` (`local` with `cfg.extensions.os`, `docker`, `ssh`, `modal`, `daytona`, `vercel`), loads `HookRunner` (`hooks.json`), attaches `fallback_transport`, and consumes `TurnOutcome::{should_review_skill, should_review_memory}` via `maybe_run_post_turn_curator`; `build_transport` integrates `auto_detect_provider` & `CredentialPool`; `hermes voice listen|session` runs the full `VoiceSessionController` pipeline.
- **[VERIFIED]:** `crates/hermes-cli/tests/wave2c_final_wiring_tests.rs` (5 live runtime-wiring tests) + full workspace `114/114` tests, `clippy --all-targets -D warnings`, `cargo fmt --check`, **0 `PARTIAL_WIRING`**, and **0 `PENDING`** across `PARITY_MATRIX.md` and `EXTENSIONS_ROADMAP.md`.

---

## Proposed Tahap 2 Execution Plan (Pending User Approval)

1. **P0 — Unified Runtime & Gateway Live Inbound Engine**:
   - Unify `hermes gateway run` so it starts **one shared runtime** hosting: `GatewayRunner` (loading `$HERMES_HOME/.env`), **live inbound loops** for configured platforms (Telegram `getUpdates` long-poll, Discord/Slack/Mattermost/SimpleX WS, Signal/Matrix/ntfy poll, unified HTTP webhook listener for WhatsApp Cloud/LINE/Teams/Google Chat/SMS/BlueBubbles/Webhook) routed through `TwoStageMessageGuard` → `AllowlistPolicy`/`PairingStore` → persistent `SessionDb` → `send_typing()` → `AIAgent::run_conversation()` → `adapter.send()`, **`CronRunner` with all active adapters registered**, AND embedded **`ApiServerHandle` + `DashboardState`** sharing one `DashboardTelemetryHub` + `DashboardApprovalQueue`!
2. **P0 — Unified Production `AgentBuilder` + `.env` & Provider Override Fixes**:
   - Load `$HERMES_HOME/.env` at the top of `main.rs` (before subcommand dispatch) and propagate to all subcommands.
   - Fix all 4 `build_transport` bugs (`OPENAI_BASE_URL` in `.env`, `OPENAI_API_KEY` precedence when `OPENAI_BASE_URL` is set, auto `ApiMode::ChatCompletions` on `OPENAI_BASE_URL`, and `default_base_url` not hijacking `model.provider`), plus `AuthStore` & `cfg.providers` lookup.
   - Replace stripped-down `default_agent_factory()` with a unified `build_production_agent()` wiring all 60 tools, `McpManager`, `register_wasm_plugins_from_dir`, `FileCronStore`, `HermesApprovalGate` (bridged to `DashboardApprovalQueue`), `LocalSubagentRunner`, `MemoryStore`, `Skills`, `SessionDb`, `BudgetGuard`, `ModelRouter` (when `extensions.router.enabled`), `SemanticMemoryIndex` (auto-indexing + `OpenAiCompatEmbeddingProvider`), `with_replay_recording` (when enabled/default), and `DashboardTelemetryHub` emitter!
   - Also wire `ToolRegistry` into `hermes-batch` and `hermes replay --live-tools`.
3. **P0 — Security, Secret Redaction & `stderr` Observability**:
   - Redact secrets in `hermes auth` & `hermes config` using `hermes_types::redaction::Redactor`.
   - Strip bot tokens/passwords from `reqwest::Error` messages in `telegram.rs` & `bluebubbles.rs`.
   - Emit structured diagnostic logs to `stderr` across `gateway`, `cron`, `dashboard`, `mcp`, `budget`, and `api_server` (eliminating silent `let _ = ...` on critical paths).
   - Remove hardcoded `"hermes-local-vault"` passphrase and protect `AuthStore::load` against silent overwrite.
4. **P1 — Dashboard SPA Controls & Async Streaming TUI + Real Slash/Subcommand Wiring**:
   - Complete `index.html` with Approve/Deny buttons (`POST /api/dashboard/approvals`), Skills Editor (`PUT /api/dashboard/skills`), Cron Create/Delete (`POST`/`DELETE /api/dashboard/cron`), `#budgetCards` rendering, and proper `r.ok` error banners.
   - Refactor TUI loop (`tui/mod.rs`) to run `AIAgent::run_conversation` asynchronously on a spawned task with live event channel (streaming tokens, `<think>`, tool lane, subagent dock, Ctrl+C interrupt, `!cmd` execution, and working `/compress`, `/undo`, `/stop`, `/steer`, `/yolo` toggle).
   - Wire real handlers for high-value slash commands & subcommands, add live runtime-wiring integration tests, and reconcile `PARITY_MATRIX.md` & `EXTENSIONS_ROADMAP.md`.
