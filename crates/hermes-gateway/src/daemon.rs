//! `GatewayRunner` daemon lifecycle, profile multiplexing, token locks,
//! live inbound polling/webhook dispatch (`TwoStageMessageGuard` -> `AllowlistPolicy`/`PairingStore`
//! -> persistent `AIAgent` session -> `send_typing` -> `adapter.send`), and telemetry emission.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use hermes_core::agent::AIAgent;
use hermes_types::redaction::{log_stderr, sanitize_error_text};
use hermes_types::traits::{RuntimeTelemetryEvent, TelemetrySink};
use hermes_types::wire::{ContentPart, ImageUrl, MessageContent};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

use crate::GatewayAgentFactory;
use crate::adapter::{
    AttachmentKind, MessageEvent, PlatformAdapter, TwoStageMessageGuard, WebhookDispatchResult,
};
use crate::bots::{BotChainGuard, BotRoster, DEFAULT_MAX_HOPS, NO_REPLY_MARKER};
use crate::ipc::{ControlIpcServer, default_control_handler};
use crate::pairing::{PairingStore, RequestCodeOutcome};
use crate::session::{AllowlistPolicy, Platform, build_session_key};

/// Exclusive token lock preventing two gateway processes from polling the same bot token.
pub struct TokenLock {
    pub path: PathBuf,
    _file: File,
}

impl TokenLock {
    /// Acquire a non-blocking exclusive OS lock on a hashed token file inside `locks_dir`.
    pub fn acquire(locks_dir: &Path, platform: Platform, token: &str) -> Result<Self, String> {
        std::fs::create_dir_all(locks_dir)
            .map_err(|e| format!("failed to create token lock dir: {e}"))?;
        let digest = hex::encode(Sha256::digest(token.as_bytes()));
        let path = locks_dir.join(format!("{}-{}.lock", platform.as_str(), &digest[..16]));
        let file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| format!("failed to open token lock '{}': {e}", path.display()))?;
        file.try_lock().map_err(|e| {
            format!(
                "bot token for {} is already locked by another gateway instance: {e}",
                platform.as_str()
            )
        })?;
        Ok(Self { path, _file: file })
    }
}

/// Active outbound route `(adapter, chat_id)` for an in-flight session.
pub type ActiveRoute = (Arc<dyn PlatformAdapter>, String);

/// Optional async speech-to-text hook for transcribing inbound voice/audio attachments.
#[async_trait]
pub trait AudioTranscriber: Send + Sync {
    async fn transcribe(&self, audio_path: &Path) -> Result<String, String>;
}

/// Shared inbound runtime state cloned into spawned polling & webhook tasks.
pub struct InboundRuntime {
    pub guard: Arc<TwoStageMessageGuard>,
    pub pairing: Arc<PairingStore>,
    pub allowlist: Mutex<AllowlistPolicy>,
    pub platform_allowlists: Mutex<BTreeMap<Platform, AllowlistPolicy>>,
    pub bot_chain: Arc<BotChainGuard>,
    pub bot_roster: Mutex<BotRoster>,
    pub agent_factory: Mutex<Option<GatewayAgentFactory>>,
    pub telemetry: Mutex<Option<Arc<dyn TelemetrySink>>>,
    pub stt_transcriber: Mutex<Option<Arc<dyn AudioTranscriber>>>,
    pub sessions: AsyncMutex<BTreeMap<String, Arc<AsyncMutex<AIAgent>>>>,
    pub interrupts: Mutex<BTreeMap<String, Arc<hermes_core::interrupt::InterruptController>>>,
    pub active_routes: Mutex<BTreeMap<String, ActiveRoute>>,
}

impl InboundRuntime {
    fn new(home: &Path, guard: Arc<TwoStageMessageGuard>) -> Self {
        Self {
            guard,
            pairing: Arc::new(PairingStore::new(home.join("pairing"))),
            allowlist: Mutex::new(AllowlistPolicy::default()),
            platform_allowlists: Mutex::new(BTreeMap::new()),
            bot_chain: Arc::new(BotChainGuard::new(true, DEFAULT_MAX_HOPS, false)),
            bot_roster: Mutex::new(BotRoster::default()),
            agent_factory: Mutex::new(None),
            telemetry: Mutex::new(None),
            stt_transcriber: Mutex::new(None),
            sessions: AsyncMutex::new(BTreeMap::new()),
            interrupts: Mutex::new(BTreeMap::new()),
            active_routes: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn set_stt_transcriber(&self, transcriber: Option<Arc<dyn AudioTranscriber>>) {
        *self.stt_transcriber.lock() = transcriber;
    }

    /// Build `MessageContent` for an inbound `MessageEvent`, converting image attachments
    /// into multimodal `ContentPart::ImageUrl` data URLs, document attachments into local-path
    /// context blocks, and audio/voice attachments into STT transcripts (when configured) or
    /// local-path + duration metadata.
    async fn build_inbound_content(&self, event: &MessageEvent) -> MessageContent {
        if event.attachments.is_empty() {
            return MessageContent::Text(event.text.clone());
        }

        let mut notes: Vec<String> = Vec::new();
        let mut image_parts: Vec<ContentPart> = Vec::new();
        let stt = self.stt_transcriber.lock().clone();

        for att in &event.attachments {
            match att.kind {
                AttachmentKind::Image => {
                    notes.push(format!(
                        "[Attached Image: file_name={}, mime={}, size={} bytes, local_path={}]",
                        att.file_name, att.mime_type, att.size_bytes, att.local_path
                    ));
                    if let Some(ref b64) = att.base64_data {
                        image_parts.push(ContentPart::ImageUrl {
                            image_url: ImageUrl {
                                url: format!("data:{};base64,{b64}", att.mime_type),
                                detail: Some("auto".to_string()),
                            },
                        });
                    }
                }
                AttachmentKind::Document => {
                    notes.push(format!(
                        "[Attached Document: file_name={}, mime={}, size={} bytes, local_path={}]\n\
                         You can inspect this file using `read_file` or `execute_code`.",
                        att.file_name, att.mime_type, att.size_bytes, att.local_path
                    ));
                }
                AttachmentKind::Audio => {
                    let dur = att
                        .duration_secs
                        .map(|d| format!(", duration={d}s"))
                        .unwrap_or_default();
                    if let Some(ref transcriber) = stt {
                        match transcriber.transcribe(Path::new(&att.local_path)).await {
                            Ok(transcript) if !transcript.trim().is_empty() => {
                                notes.push(format!(
                                    "[Voice Transcript ({}{dur})]: {}",
                                    att.file_name,
                                    transcript.trim()
                                ));
                                continue;
                            }
                            Ok(_) => {}
                            Err(e) => {
                                log_stderr(
                                    "WARN",
                                    "gateway",
                                    &format!(
                                        "STT transcription failed for {}: {}",
                                        att.file_name,
                                        sanitize_error_text(&e)
                                    ),
                                );
                            }
                        }
                    }
                    notes.push(format!(
                        "[Attached Audio: file_name={}, mime={}, size={} bytes{dur}, local_path={}]",
                        att.file_name, att.mime_type, att.size_bytes, att.local_path
                    ));
                }
            }
        }

        let joined_notes = notes.join("\n");
        let combined_text = if event.text.trim().is_empty() {
            joined_notes
        } else {
            format!("{}\n\n{joined_notes}", event.text.trim())
        };

        if image_parts.is_empty() {
            MessageContent::Text(combined_text)
        } else {
            let mut parts = Vec::with_capacity(image_parts.len() + 1);
            parts.push(ContentPart::Text {
                text: combined_text,
            });
            parts.extend(image_parts);
            MessageContent::Parts(parts)
        }
    }

    /// Clear cached in-memory `AIAgent` sessions so the next turn picks up updated
    /// `MEMORY.md` / `USER.md` / `SOUL.md` / `SKILL.md` from disk (Wave 3 Bug #9).
    pub async fn invalidate_sessions(&self) {
        self.sessions.lock().await.clear();
        log_stderr(
            "INFO",
            "gateway",
            "invalidated cached gateway sessions after Dashboard memory/skills update",
        );
    }

    /// Notify the originating chat platform (e.g. Telegram) that a pending approval was queued
    /// in the Web Dashboard (Wave 3 Bug #7).
    pub fn notify_pending_approval(&self, session_key: &str, title: &str, detail: &str) {
        let route = self.active_routes.lock().get(session_key).cloned();
        if let Some((adapter, chat_id)) = route {
            let summary: String = format!("{title}: {detail}").chars().take(180).collect();
            let msg = format!(
                "⚠️ Menunggu persetujuan untuk aksi: {summary}\nSilakan klik Approve/Deny di Dashboard (/dashboard -> Cron & Approvals)."
            );
            tokio::spawn(async move {
                if let Err(e) = adapter.send(&chat_id, &msg, None).await {
                    log_stderr(
                        "WARN",
                        "gateway",
                        &format!(
                            "failed to send approval notice on {}: {}",
                            adapter.platform().as_str(),
                            sanitize_error_text(&e)
                        ),
                    );
                }
            });
        }
    }

    fn is_authorized(
        &self,
        platform: Platform,
        user_id: Option<&str>,
        chat_id: Option<&str>,
    ) -> bool {
        let global = self.allowlist.lock().clone();
        if global.allow_all_users {
            return true;
        }
        if let Some(plat_policy) = self.platform_allowlists.lock().get(&platform).cloned() {
            return plat_policy.is_authorized(platform, user_id, chat_id, Some(&self.pairing));
        }
        global.is_authorized(platform, user_id, chat_id, Some(&self.pairing))
    }

    fn emit_telemetry(&self, kind: &str, session_id: Option<String>, detail: String) {
        if let Some(sink) = self.telemetry.lock().clone() {
            sink.emit(RuntimeTelemetryEvent {
                kind: kind.to_string(),
                session_id,
                detail,
                latency_ms: None,
                cost_usd: None,
            });
        }
    }

    /// Execute the full inbound pipeline for a single `MessageEvent`:
    /// `TwoStageMessageGuard` -> `AllowlistPolicy`/`PairingStore` -> `SessionKey`
    /// -> `send_typing()` -> `AIAgent::run_conversation()` -> `adapter.send()`.
    pub async fn dispatch_event(
        &self,
        profile: &str,
        adapter: Arc<dyn PlatformAdapter>,
        event: MessageEvent,
    ) {
        let platform = adapter.platform();
        if !self.guard.admit_message(&event.message_id) {
            return;
        }

        let user_id = event.source.user_id.as_deref();
        let chat_id = event.source.chat_id.as_str();

        if !self.is_authorized(platform, user_id, Some(chat_id)) {
            let uid = user_id.unwrap_or(chat_id);
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let reply = match self.pairing.request_code(platform.as_str(), uid, now) {
                Ok(RequestCodeOutcome::Issued(code)) => {
                    log_stderr(
                        "WARN",
                        "gateway",
                        &format!(
                            "unauthorized sender '{}' on {} (chat={}); issued pairing code {}",
                            uid,
                            platform.as_str(),
                            chat_id,
                            code
                        ),
                    );
                    format!(
                        "Access not yet authorized. Pairing code: `{code}`.\n\
                         Approve this user via `hermes pairing approve {} {code}` or set `{}_ALLOWED_USERS={uid}` / `GATEWAY_ALLOW_ALL_USERS=true`.",
                        platform.as_str(),
                        platform.as_str().to_ascii_uppercase(),
                    )
                }
                Ok(RequestCodeOutcome::RateLimited { retry_after_secs }) => format!(
                    "Pairing request rate-limited. Please wait {retry_after_secs}s or ask the operator to authorize user `{uid}`."
                ),
                Ok(RequestCodeOutcome::PendingCapacityReached) => format!(
                    "Pairing queue is temporarily full. Please try again shortly or ask the operator to authorize user `{uid}`."
                ),
                Ok(RequestCodeOutcome::AlreadyApproved) => String::new(),
                Err(e) => {
                    log_stderr("ERROR", "gateway", &format!("pairing store error: {e}"));
                    format!("Access not authorized for user `{uid}`.")
                }
            };
            if !reply.is_empty() {
                if let Err(e) = adapter.send(chat_id, &reply, None).await {
                    log_stderr(
                        "ERROR",
                        "gateway",
                        &format!(
                            "failed to send pairing prompt on {}: {}",
                            platform.as_str(),
                            sanitize_error_text(&e)
                        ),
                    );
                }
                return;
            }
        }

        let session_key = build_session_key(&event.source, false, false, Some(profile));
        let trimmed_cmd = event.text.trim();
        let cmd_token = trimmed_cmd
            .split_whitespace()
            .next()
            .unwrap_or("")
            .split('@')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();

        // Fast-path `/stop` BEFORE acquiring `session_lock` so an in-flight LLM/tool turn
        // is cancelled immediately via `InterruptController` (Wave 3 Bug #6).
        if cmd_token == "/stop" {
            let intr = self.interrupts.lock().get(&session_key).cloned();
            let reply = if let Some(controller) = intr {
                controller.interrupt(Some("chat:/stop"), false).await;
                "⏹️ Stopped the active turn."
            } else {
                "ℹ️ No active turn is currently running for this chat."
            };
            let _ = adapter.send(chat_id, reply, None).await;
            return;
        }

        let session_lock = self.guard.session_lock(&session_key);
        let _turn_guard = session_lock.lock().await;

        // Fast-path `/new` or `/reset` to clear conversation context for this chat (Wave 3 Bug #6).
        if cmd_token == "/new" || cmd_token == "/reset" {
            if let Some(existing) = self.sessions.lock().await.remove(&session_key) {
                let mut guard = existing.lock().await;
                guard.messages.clear();
            }
            self.interrupts.lock().remove(&session_key);
            let _ = adapter
                .send(chat_id, "✨ Started a fresh conversation session.", None)
                .await;
            return;
        }

        // Bot Mode anti-loop / hop-limit guard (`bots/dm_chain.py`).
        let bot_author = user_id.and_then(|uid| {
            if uid.starts_with("bot:") {
                Some(uid.to_string())
            } else {
                self.bot_roster.lock().resolve(uid).map(|b| b.author_id())
            }
        });
        let is_no_reply = event.text.to_ascii_lowercase().contains(NO_REPLY_MARKER);
        self.bot_chain
            .on_turn_start(&session_key, bot_author.as_deref(), 0, is_no_reply);
        if bot_author.is_some() && is_no_reply {
            log_stderr(
                "INFO",
                "gateway",
                &format!(
                    "suppressed bot-loop reply for session={} author={}",
                    session_key,
                    bot_author.as_deref().unwrap_or("bot")
                ),
            );
            return;
        }

        log_stderr(
            "INFO",
            "gateway",
            &format!(
                "inbound platform={} chat={} user={} session={}",
                platform.as_str(),
                chat_id,
                user_id.unwrap_or("unknown"),
                session_key
            ),
        );
        self.emit_telemetry(
            "turn_start",
            Some(session_key.clone()),
            format!("inbound {} chat={chat_id}", platform.as_str()),
        );

        if let Err(e) = adapter.send_typing(chat_id).await {
            log_stderr(
                "WARN",
                "gateway",
                &format!(
                    "send_typing failed on {}: {}",
                    platform.as_str(),
                    sanitize_error_text(&e)
                ),
            );
        }

        // Keep typing indicator alive every 4s while LLM/tools are running (Wave 3 Bug #6).
        let typing_cancel = CancellationToken::new();
        let typing_cancel_bg = typing_cancel.clone();
        let typing_adapter = Arc::clone(&adapter);
        let typing_chat = chat_id.to_string();
        let typing_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = typing_cancel_bg.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_secs(4)) => {
                        let _ = typing_adapter.send_typing(&typing_chat).await;
                    }
                }
            }
        });

        let Some(factory) = self.agent_factory.lock().clone() else {
            typing_cancel.cancel();
            typing_task.abort();
            log_stderr(
                "ERROR",
                "gateway",
                "inbound message dropped: no agent_factory configured on GatewayRunner",
            );
            let _ = adapter
                .send(
                    chat_id,
                    "Hermes gateway is starting up (agent factory not configured).",
                    None,
                )
                .await;
            return;
        };

        let agent_arc = {
            let mut map = self.sessions.lock().await;
            if let Some(existing) = map.get(&session_key) {
                Arc::clone(existing)
            } else {
                match factory(&session_key, None) {
                    Ok(agent) => {
                        self.interrupts
                            .lock()
                            .insert(session_key.clone(), Arc::clone(&agent.interrupts));
                        let arc = Arc::new(AsyncMutex::new(agent));
                        map.insert(session_key.clone(), Arc::clone(&arc));
                        arc
                    }
                    Err(e) => {
                        typing_cancel.cancel();
                        typing_task.abort();
                        let safe = sanitize_error_text(&e);
                        log_stderr(
                            "ERROR",
                            "gateway",
                            &format!("failed to initialize agent for {session_key}: {safe}"),
                        );
                        let _ = adapter
                            .send(
                                chat_id,
                                &format!("Hermes could not initialize the LLM provider: {safe}"),
                                None,
                            )
                            .await;
                        return;
                    }
                }
            }
        };

        self.active_routes.lock().insert(
            session_key.clone(),
            (Arc::clone(&adapter), chat_id.to_string()),
        );

        let user_content = self.build_inbound_content(&event).await;
        let mut agent = agent_arc.lock().await;
        let reply_text = match agent.run_conversation_content(user_content).await {
            Ok(outcome) => {
                if outcome.final_text.trim().is_empty() {
                    "(No response generated.)".to_string()
                } else {
                    outcome.final_text
                }
            }
            Err(e) => {
                let safe = sanitize_error_text(&e.to_string());
                log_stderr(
                    "ERROR",
                    "gateway",
                    &format!("agent turn failed for {session_key}: {safe}"),
                );
                format!("Sorry, I encountered an error while processing your request: {safe}")
            }
        };
        drop(agent);
        self.active_routes.lock().remove(&session_key);
        typing_cancel.cancel();
        typing_task.abort();

        let reply_meta = event.source.thread_id.as_ref().map(|tid| {
            serde_json::json!({
                "thread_id": tid,
                "message_thread_id": tid,
            })
        });
        match adapter
            .send(chat_id, &reply_text, reply_meta.as_ref())
            .await
        {
            Ok(res) if res.success => {
                log_stderr(
                    "INFO",
                    "gateway",
                    &format!(
                        "outbound platform={} chat={} ok",
                        platform.as_str(),
                        chat_id
                    ),
                );
                self.emit_telemetry(
                    "turn_end",
                    Some(session_key),
                    format!("outbound {} chat={chat_id}", platform.as_str()),
                );
            }
            Ok(res) => {
                let err_msg = sanitize_error_text(res.error.as_deref().unwrap_or("unknown"));
                log_stderr(
                    "ERROR",
                    "gateway",
                    &format!(
                        "outbound send error on {} chat={}: {}",
                        platform.as_str(),
                        chat_id,
                        err_msg
                    ),
                );
            }
            Err(e) => {
                log_stderr(
                    "ERROR",
                    "gateway",
                    &format!(
                        "outbound send failed on {} chat={}: {}",
                        platform.as_str(),
                        chat_id,
                        sanitize_error_text(&e)
                    ),
                );
            }
        }
    }
}

/// Multi-profile gateway daemon runner with live inbound polling & webhook dispatch.
pub struct GatewayRunner {
    pub home: PathBuf,
    pub primary_profile: String,
    pub served_profiles: HashSet<String>,
    pub guard: Arc<TwoStageMessageGuard>,
    pub cancel: CancellationToken,
    pub inbound: Arc<InboundRuntime>,
    adapters: Mutex<BTreeMap<(String, Platform), Arc<dyn PlatformAdapter>>>,
    token_locks: Mutex<Vec<TokenLock>>,
    ipc: Mutex<Option<ControlIpcServer>>,
    inbound_handles: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl GatewayRunner {
    pub fn new(home: impl AsRef<Path>, primary_profile: impl Into<String>) -> Self {
        let primary = primary_profile.into();
        let mut served = HashSet::new();
        served.insert("default".to_string());
        served.insert(primary.clone());
        let guard = Arc::new(TwoStageMessageGuard::new(2000, Duration::from_secs(300)));
        let inbound = Arc::new(InboundRuntime::new(home.as_ref(), Arc::clone(&guard)));
        Self {
            home: home.as_ref().to_path_buf(),
            primary_profile: primary,
            served_profiles: served,
            guard,
            cancel: CancellationToken::new(),
            inbound,
            adapters: Mutex::new(BTreeMap::new()),
            token_locks: Mutex::new(Vec::new()),
            ipc: Mutex::new(None),
            inbound_handles: Mutex::new(Vec::new()),
        }
    }

    /// Configure the live inbound `AIAgent` factory, telemetry sink, and env-driven allowlist policy.
    pub fn configure_inbound(
        &self,
        factory: GatewayAgentFactory,
        telemetry: Option<Arc<dyn TelemetrySink>>,
        env_map: &BTreeMap<String, String>,
    ) {
        *self.inbound.agent_factory.lock() = Some(factory);
        *self.inbound.telemetry.lock() = telemetry;

        let lookup = |k: &str| -> Option<String> {
            std::env::var(k)
                .ok()
                .filter(|v| !v.trim().is_empty())
                .or_else(|| env_map.get(k).cloned().filter(|v| !v.trim().is_empty()))
        };

        let allow_all = lookup("GATEWAY_ALLOW_ALL_USERS").is_some_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
        });
        let global_users = lookup("GATEWAY_ALLOWED_USERS").unwrap_or_default();
        let mut global = AllowlistPolicy::from_csv(&global_users, "");
        if allow_all {
            global.allow_all_users = true;
        }
        *self.inbound.allowlist.lock() = global;

        let platform_envs = [
            (
                Platform::Telegram,
                "TELEGRAM_ALLOWED_USERS",
                "TELEGRAM_ALLOWED_CHATS",
            ),
            (
                Platform::Discord,
                "DISCORD_ALLOWED_USERS",
                "DISCORD_ALLOWED_CHATS",
            ),
            (
                Platform::Slack,
                "SLACK_ALLOWED_USERS",
                "SLACK_ALLOWED_CHATS",
            ),
            (
                Platform::Whatsapp,
                "WHATSAPP_ALLOWED_USERS",
                "WHATSAPP_ALLOWED_CHATS",
            ),
            (
                Platform::WhatsappCloud,
                "WHATSAPP_CLOUD_ALLOWED_USERS",
                "WHATSAPP_CLOUD_ALLOWED_CHATS",
            ),
            (
                Platform::Signal,
                "SIGNAL_ALLOWED_USERS",
                "SIGNAL_ALLOWED_CHATS",
            ),
            (
                Platform::Matrix,
                "MATRIX_ALLOWED_USERS",
                "MATRIX_ALLOWED_CHATS",
            ),
            (
                Platform::Mattermost,
                "MATTERMOST_ALLOWED_USERS",
                "MATTERMOST_ALLOWED_CHATS",
            ),
            (
                Platform::Email,
                "EMAIL_ALLOWED_USERS",
                "EMAIL_ALLOWED_CHATS",
            ),
            (Platform::Sms, "SMS_ALLOWED_USERS", "SMS_ALLOWED_CHATS"),
            (Platform::Line, "LINE_ALLOWED_USERS", "LINE_ALLOWED_CHATS"),
            (
                Platform::Teams,
                "TEAMS_ALLOWED_USERS",
                "TEAMS_ALLOWED_CHATS",
            ),
            (
                Platform::GoogleChat,
                "GOOGLE_CHAT_ALLOWED_USERS",
                "GOOGLE_CHAT_ALLOWED_CHATS",
            ),
            (
                Platform::Bluebubbles,
                "BLUEBUBBLES_ALLOWED_USERS",
                "BLUEBUBBLES_ALLOWED_CHATS",
            ),
            (Platform::Irc, "IRC_ALLOWED_USERS", "IRC_ALLOWED_CHATS"),
        ];
        let mut plat_map = self.inbound.platform_allowlists.lock();
        for (plat, u_key, c_key) in platform_envs {
            let u = lookup(u_key).unwrap_or_default();
            let c = lookup(c_key).unwrap_or_default();
            if !u.is_empty() || !c.is_empty() {
                plat_map.insert(plat, AllowlistPolicy::from_csv(&u, &c));
            }
        }
    }

    pub fn add_multiplex_profile(&mut self, profile: impl Into<String>) {
        self.served_profiles.insert(profile.into());
    }

    pub fn serves_profile(&self, profile: &str) -> bool {
        self.served_profiles.contains(profile)
    }

    pub fn register_adapter(&self, profile: &str, adapter: Arc<dyn PlatformAdapter>) {
        self.adapters
            .lock()
            .insert((profile.to_string(), adapter.platform()), adapter);
    }

    pub fn get_adapter(
        &self,
        profile: &str,
        platform: Platform,
    ) -> Option<Arc<dyn PlatformAdapter>> {
        self.adapters
            .lock()
            .get(&(profile.to_string(), platform))
            .cloned()
    }

    pub fn active_adapters(&self) -> Vec<(String, Arc<dyn PlatformAdapter>)> {
        self.adapters
            .lock()
            .iter()
            .map(|((profile, _), a)| (profile.clone(), Arc::clone(a)))
            .collect()
    }

    pub fn acquire_token_lock(&self, platform: Platform, token: &str) -> Result<(), String> {
        let lock = TokenLock::acquire(&self.home.join("locks"), platform, token)?;
        self.token_locks.lock().push(lock);
        Ok(())
    }

    /// Route an inbound HTTP webhook (`/webhooks/<platform>`) to the matching registered adapter
    /// and asynchronously dispatch any parsed `MessageEvent`s through the inbound pipeline.
    pub fn handle_platform_webhook(
        &self,
        platform: Platform,
        method: &str,
        query: &str,
        headers: &HashMap<String, String>,
        body: &[u8],
    ) -> Result<WebhookDispatchResult, String> {
        let adapter = self
            .get_adapter(&self.primary_profile, platform)
            .or_else(|| self.get_adapter("default", platform))
            .ok_or_else(|| format!("platform '{}' is not configured", platform.as_str()))?;
        let res = adapter.handle_webhook(method, query, headers, body)?;
        if !res.events.is_empty() {
            let inbound = Arc::clone(&self.inbound);
            let profile = self.primary_profile.clone();
            let events = res.events.clone();
            tokio::spawn(async move {
                for ev in events {
                    inbound
                        .dispatch_event(&profile, Arc::clone(&adapter), ev)
                        .await;
                }
            });
        }
        Ok(res)
    }

    /// Start the local control IPC server, connect all registered adapters, and spawn live
    /// inbound polling/WS/TCP loops for every polling adapter when `agent_factory` is configured.
    pub async fn start(&self) -> Result<String, String> {
        // Clean up any stale or dead-PID turn leases left behind by a prior crash (Wave 3 Bug #1).
        let state_db = self.home.join("state.db");
        if state_db.exists()
            && let Ok(db) = hermes_memory::sqlite::SessionDb::open(
                &state_db,
                &hermes_types::config::DatabaseConfig::default(),
            )
            && let Ok(cleaned) = db.cleanup_stale_turn_leases()
            && cleaned > 0
        {
            log_stderr(
                "INFO",
                "gateway",
                &format!("cleaned up {cleaned} stale turn lease(s) on startup"),
            );
        }

        let profiles: Vec<String> = self.served_profiles.iter().cloned().collect();
        let handler = default_control_handler(self.primary_profile.clone(), profiles);
        let server = ControlIpcServer::start(&self.home, handler).await?;
        let endpoint = server.endpoint.clone();
        *self.ipc.lock() = Some(server);

        let entries = self.active_adapters();
        let has_factory = self.inbound.agent_factory.lock().is_some();

        for (profile, adapter) in entries {
            let pname = adapter.platform().as_str();
            adapter.connect().await.map_err(|e| {
                let safe = sanitize_error_text(&e);
                log_stderr(
                    "ERROR",
                    "gateway",
                    &format!("adapter '{pname}' connect failed: {safe}"),
                );
                safe
            })?;
            log_stderr(
                "INFO",
                "gateway",
                &format!("adapter '{pname}' connected (profile={profile})"),
            );

            if has_factory && adapter.is_polling_adapter() {
                let cancel = self.cancel.clone();
                let inbound = Arc::clone(&self.inbound);
                let poll_adapter = Arc::clone(&adapter);
                let poll_profile = profile.clone();
                let handle = tokio::spawn(async move {
                    let mut backoff_secs = 1u64;
                    log_stderr(
                        "INFO",
                        "gateway",
                        &format!("started inbound polling loop for '{pname}'"),
                    );
                    loop {
                        if cancel.is_cancelled() {
                            break;
                        }
                        let poll_res = tokio::select! {
                            _ = cancel.cancelled() => break,
                            res = poll_adapter.poll_inbound(15) => res,
                        };
                        match poll_res {
                            Ok(events) => {
                                backoff_secs = 1;
                                for ev in events {
                                    // Spawn concurrently so the polling loop never blocks on slow
                                    // LLM turns and `/stop` is processed immediately (Wave 3 Bug #6).
                                    let inb = Arc::clone(&inbound);
                                    let prof = poll_profile.clone();
                                    let adp = Arc::clone(&poll_adapter);
                                    tokio::spawn(async move {
                                        inb.dispatch_event(&prof, adp, ev).await;
                                    });
                                }
                                // Brief yield between polls for non-long-poll adapters
                                if poll_adapter.platform() != Platform::Telegram
                                    && poll_adapter.platform() != Platform::Matrix
                                {
                                    tokio::select! {
                                        _ = cancel.cancelled() => break,
                                        _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                                    }
                                }
                            }
                            Err(e) => {
                                log_stderr(
                                    "WARN",
                                    "gateway",
                                    &format!(
                                        "inbound poll error on '{}' (retry in {}s): {}",
                                        pname,
                                        backoff_secs,
                                        sanitize_error_text(&e)
                                    ),
                                );
                                tokio::select! {
                                    _ = cancel.cancelled() => break,
                                    _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                                }
                                backoff_secs = (backoff_secs * 2).min(30);
                            }
                        }
                    }
                    log_stderr(
                        "INFO",
                        "gateway",
                        &format!("stopped inbound polling loop for '{pname}'"),
                    );
                });
                self.inbound_handles.lock().push(handle);
            }
        }
        Ok(endpoint)
    }

    /// Gracefully cancel inbound loops, disconnect adapters, and shut down IPC.
    pub async fn shutdown(&self) {
        self.cancel.cancel();
        let handles: Vec<_> = self.inbound_handles.lock().drain(..).collect();
        for h in handles {
            h.abort();
        }
        let adapters: Vec<Arc<dyn PlatformAdapter>> =
            self.adapters.lock().values().cloned().collect();
        for adapter in adapters {
            if let Err(e) = adapter.disconnect().await {
                log_stderr(
                    "WARN",
                    "gateway",
                    &format!(
                        "adapter '{}' disconnect error: {}",
                        adapter.platform().as_str(),
                        sanitize_error_text(&e)
                    ),
                );
            }
        }
        if let Some(ipc) = self.ipc.lock().take() {
            ipc.shutdown();
        }
    }
}
