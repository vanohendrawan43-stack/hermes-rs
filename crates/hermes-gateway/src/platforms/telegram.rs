//! Telegram Bot API adapter mirrored from `./reference/hermes-agent/plugins/platforms/telegram/`.
//!
//! - Env var: `TELEGRAM_BOT_TOKEN` (optional override `TELEGRAM_API_BASE`)
//! - Long-poll `getUpdates` + `parse_update` (DM, group, forum `message_thread_id`)
//! - Multimodal inbound: `photo` (highest resolution), `document` (PDF/CSV/XLSX/TXT/JSON/MD),
//!   and `voice`/`audio` downloaded safely to `$HERMES_HOME/attachments/telegram/` (max 15 MiB)
//!   with token-redacted error reporting
//! - Outbound `sendMessage` with UTF-16 4096-unit chunking, `message_thread_id`,
//!   Markdown/HTML `parse_mode` with automatic plain-text fallback on HTTP 400
//! - `sendChatAction` (`typing`)

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};

use async_trait::async_trait;
use base64::Engine as _;
use hermes_types::paths::HermesPaths;
use hermes_types::redaction::{log_stderr, sanitize_error_text};
use serde_json::{Value, json};

use crate::adapter::{
    AttachmentKind, InboundAttachment, MessageEvent, MessageType, PlatformAdapter, SendResult,
};
use crate::platforms::build_http_client;
use crate::session::{Platform, SessionSource};

pub const DEFAULT_TELEGRAM_API_BASE: &str = "https://api.telegram.org";
pub const MAX_TELEGRAM_FILE_BYTES: usize = 15 * 1024 * 1024;
pub const MAX_INLINE_IMAGE_BYTES: usize = 4 * 1024 * 1024;

pub struct TelegramAdapter {
    token: String,
    api_base: String,
    client: reqwest::Client,
    last_update_id: AtomicI64,
    attachments_dir: PathBuf,
}

impl TelegramAdapter {
    pub fn new(token: impl Into<String>, api_base: Option<String>) -> Self {
        let base = api_base
            .unwrap_or_else(|| DEFAULT_TELEGRAM_API_BASE.to_string())
            .trim_end_matches('/')
            .to_string();
        let client = build_http_client(&base);
        let attachments_dir = HermesPaths::resolve(None)
            .map(|p| p.attachments_dir().join("telegram"))
            .unwrap_or_else(|_| {
                std::env::temp_dir()
                    .join("hermes-attachments")
                    .join("telegram")
            });
        Self {
            token: token.into(),
            api_base: base,
            client,
            last_update_id: AtomicI64::new(0),
            attachments_dir,
        }
    }

    pub fn with_attachments_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.attachments_dir = dir.into();
        self
    }

    pub fn from_env() -> Option<Self> {
        let token = std::env::var("TELEGRAM_BOT_TOKEN").ok()?;
        if token.trim().is_empty() {
            return None;
        }
        let base = std::env::var("TELEGRAM_API_BASE")
            .ok()
            .filter(|s| !s.trim().is_empty());
        Some(Self::new(token.trim(), base))
    }

    fn endpoint(&self, method: &str) -> String {
        format!("{}/bot{}/{method}", self.api_base, self.token)
    }

    fn file_endpoint(&self, file_path: &str) -> String {
        let trimmed = file_path.trim_start_matches('/');
        format!("{}/file/bot{}/{trimmed}", self.api_base, self.token)
    }

    /// Download a Telegram file via `GET /getFile` -> `GET /file/bot<TOKEN>/<file_path>`,
    /// saving safely to `save_dir` with anti-traversal sanitization and a hard size cap.
    /// All errors are scrubbed with `sanitize_error_text` so the bot token is never leaked.
    pub async fn download_telegram_file(
        &self,
        file_id: &str,
        save_dir: &Path,
        preferred_name: Option<&str>,
        max_bytes: usize,
    ) -> Result<(PathBuf, Vec<u8>), String> {
        let resp = self
            .client
            .get(self.endpoint("getFile"))
            .query(&[("file_id", file_id)])
            .send()
            .await
            .map_err(|e| sanitize_error_text(&format!("telegram getFile failed: {e}")))?;

        if !resp.status().is_success() {
            return Err(sanitize_error_text(&format!(
                "telegram getFile returned HTTP {}",
                resp.status()
            )));
        }

        let val: Value = resp.json().await.map_err(|e| {
            sanitize_error_text(&format!("telegram getFile JSON parse failed: {e}"))
        })?;

        if val.get("ok").and_then(Value::as_bool) == Some(false) {
            let desc = val
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("getFile rejected");
            return Err(sanitize_error_text(&format!(
                "telegram getFile error: {desc}"
            )));
        }

        let result = val
            .get("result")
            .ok_or_else(|| "telegram getFile missing result".to_string())?;
        if let Some(reported_size) = result.get("file_size").and_then(Value::as_u64)
            && reported_size as usize > max_bytes
        {
            return Err(format!(
                "telegram file exceeds maximum allowed size ({reported_size} > {max_bytes} bytes)"
            ));
        }
        let remote_path = result
            .get("file_path")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "telegram getFile missing file_path".to_string())?;

        let dl_resp = self
            .client
            .get(self.file_endpoint(remote_path))
            .send()
            .await
            .map_err(|e| sanitize_error_text(&format!("telegram file download failed: {e}")))?;

        if !dl_resp.status().is_success() {
            return Err(sanitize_error_text(&format!(
                "telegram file download returned HTTP {}",
                dl_resp.status()
            )));
        }

        let bytes = dl_resp
            .bytes()
            .await
            .map_err(|e| sanitize_error_text(&format!("telegram file read failed: {e}")))?
            .to_vec();

        if bytes.len() > max_bytes {
            return Err(format!(
                "downloaded telegram file exceeds maximum allowed size ({} > {max_bytes} bytes)",
                bytes.len()
            ));
        }

        std::fs::create_dir_all(save_dir)
            .map_err(|e| format!("failed to create telegram attachments dir: {e}"))?;

        let fallback_name = Path::new(remote_path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("telegram_file.bin");
        let raw_name = preferred_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_name);
        let safe_base = sanitize_filename(raw_name);
        let id_prefix: String = file_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(10)
            .collect();
        let final_name = if id_prefix.is_empty() {
            safe_base
        } else {
            format!("{id_prefix}_{safe_base}")
        };
        let local_path = save_dir.join(final_name);
        std::fs::write(&local_path, &bytes)
            .map_err(|e| format!("failed to write telegram attachment: {e}"))?;

        Ok((local_path, bytes))
    }

    /// Long-poll `getUpdates` and convert new messages (including photo, document, voice, audio)
    /// into `MessageEvent`s with downloaded local attachments.
    pub async fn poll_updates(&self, timeout_secs: u64) -> Result<Vec<MessageEvent>, String> {
        let offset = self.last_update_id.load(Ordering::SeqCst);
        let mut body = json!({ "timeout": timeout_secs });
        if offset > 0 {
            body["offset"] = json!(offset + 1);
        }
        let resp = self
            .client
            .post(self.endpoint("getUpdates"))
            .json(&body)
            .send()
            .await
            .map_err(|e| sanitize_error_text(&format!("telegram getUpdates failed: {e}")))?;
        let val: Value = resp.json().await.map_err(|e| {
            sanitize_error_text(&format!("telegram getUpdates JSON parse failed: {e}"))
        })?;
        let Some(updates) = val.get("result").and_then(Value::as_array) else {
            return Ok(Vec::new());
        };
        let mut events = Vec::new();
        for upd in updates {
            if let Some(uid) = upd.get("update_id").and_then(Value::as_i64) {
                self.last_update_id.fetch_max(uid, Ordering::SeqCst);
            }
            if let Some(mut ev) = Self::parse_update(upd) {
                if let Some(msg) = upd.get("message").or_else(|| upd.get("edited_message")) {
                    self.hydrate_media_attachments(msg, &mut ev).await;
                }
                events.push(ev);
            }
        }
        Ok(events)
    }

    async fn hydrate_media_attachments(&self, msg: &Value, ev: &mut MessageEvent) {
        // 1. Photo (highest resolution = last element of `photo` array)
        if let Some(photos) = msg.get("photo").and_then(Value::as_array)
            && let Some(best) = photos.last()
            && let Some(file_id) = best.get("file_id").and_then(Value::as_str)
        {
            match self
                .download_telegram_file(
                    file_id,
                    &self.attachments_dir,
                    Some("photo.jpg"),
                    MAX_TELEGRAM_FILE_BYTES,
                )
                .await
            {
                Ok((local_path, bytes)) => {
                    let mime = infer_mime_from_path(&local_path, "image/jpeg");
                    let b64 = if bytes.len() <= MAX_INLINE_IMAGE_BYTES {
                        Some(base64::engine::general_purpose::STANDARD.encode(&bytes))
                    } else {
                        None
                    };
                    let file_name = local_path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("photo.jpg")
                        .to_string();
                    ev.attachments.push(InboundAttachment {
                        kind: AttachmentKind::Image,
                        local_path: local_path.display().to_string(),
                        mime_type: mime,
                        file_name,
                        size_bytes: bytes.len() as u64,
                        base64_data: b64,
                        duration_secs: None,
                    });
                }
                Err(e) => {
                    log_stderr(
                        "WARN",
                        "telegram",
                        &format!("failed to download photo: {}", sanitize_error_text(&e)),
                    );
                }
            }
        }

        // 2. Document (PDF, CSV, XLSX, TXT, JSON, MD, etc.)
        if let Some(doc) = msg.get("document")
            && let Some(file_id) = doc.get("file_id").and_then(Value::as_str)
        {
            let orig_name = doc.get("file_name").and_then(Value::as_str);
            let declared_mime = doc.get("mime_type").and_then(Value::as_str);
            match self
                .download_telegram_file(
                    file_id,
                    &self.attachments_dir,
                    orig_name,
                    MAX_TELEGRAM_FILE_BYTES,
                )
                .await
            {
                Ok((local_path, bytes)) => {
                    let mime = declared_mime.map(str::to_string).unwrap_or_else(|| {
                        infer_mime_from_path(&local_path, "application/octet-stream")
                    });
                    let is_image = mime.to_ascii_lowercase().starts_with("image/");
                    let b64 = if is_image && bytes.len() <= MAX_INLINE_IMAGE_BYTES {
                        Some(base64::engine::general_purpose::STANDARD.encode(&bytes))
                    } else {
                        None
                    };
                    let file_name = orig_name
                        .map(str::to_string)
                        .or_else(|| {
                            local_path
                                .file_name()
                                .and_then(|s| s.to_str())
                                .map(str::to_string)
                        })
                        .unwrap_or_else(|| "document.bin".to_string());
                    ev.attachments.push(InboundAttachment {
                        kind: if is_image {
                            AttachmentKind::Image
                        } else {
                            AttachmentKind::Document
                        },
                        local_path: local_path.display().to_string(),
                        mime_type: mime,
                        file_name,
                        size_bytes: bytes.len() as u64,
                        base64_data: b64,
                        duration_secs: None,
                    });
                }
                Err(e) => {
                    log_stderr(
                        "WARN",
                        "telegram",
                        &format!("failed to download document: {}", sanitize_error_text(&e)),
                    );
                }
            }
        }

        // 3. Voice note or Audio file
        let audio_obj = msg
            .get("voice")
            .map(|v| (v, "voice.ogg", "audio/ogg"))
            .or_else(|| msg.get("audio").map(|v| (v, "audio.mp3", "audio/mpeg")));
        if let Some((aud, default_name, default_mime)) = audio_obj
            && let Some(file_id) = aud.get("file_id").and_then(Value::as_str)
        {
            let orig_name = aud
                .get("file_name")
                .and_then(Value::as_str)
                .unwrap_or(default_name);
            let mime = aud
                .get("mime_type")
                .and_then(Value::as_str)
                .unwrap_or(default_mime)
                .to_string();
            let duration_secs = aud.get("duration").and_then(Value::as_u64);
            match self
                .download_telegram_file(
                    file_id,
                    &self.attachments_dir,
                    Some(orig_name),
                    MAX_TELEGRAM_FILE_BYTES,
                )
                .await
            {
                Ok((local_path, bytes)) => {
                    ev.attachments.push(InboundAttachment {
                        kind: AttachmentKind::Audio,
                        local_path: local_path.display().to_string(),
                        mime_type: mime,
                        file_name: orig_name.to_string(),
                        size_bytes: bytes.len() as u64,
                        base64_data: None,
                        duration_secs,
                    });
                }
                Err(e) => {
                    log_stderr(
                        "WARN",
                        "telegram",
                        &format!(
                            "failed to download audio/voice: {}",
                            sanitize_error_text(&e)
                        ),
                    );
                }
            }
        }
    }

    /// Parse a single Telegram `Update` JSON object into a `MessageEvent`.
    /// Accepts text, caption, photo, document, voice, and audio messages.
    pub fn parse_update(update: &Value) -> Option<MessageEvent> {
        let msg = update
            .get("message")
            .or_else(|| update.get("edited_message"))?;
        let text_opt = msg
            .get("text")
            .or_else(|| msg.get("caption"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let has_photo = msg
            .get("photo")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        let has_document = msg.get("document").is_some_and(Value::is_object);
        let has_audio = msg.get("voice").is_some_and(Value::is_object)
            || msg.get("audio").is_some_and(Value::is_object);

        if text_opt.is_none() && !has_photo && !has_document && !has_audio {
            return None;
        }
        let text = text_opt.unwrap_or_default();

        let chat = msg.get("chat")?;
        let chat_id = chat.get("id")?.to_string();
        let chat_type = match chat
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("private")
        {
            "private" => "dm",
            "channel" => "channel",
            _ => "group",
        };
        let mut source = SessionSource::new(Platform::Telegram, chat_id);
        source.chat_type = chat_type.to_string();
        source.chat_name = chat
            .get("title")
            .or_else(|| chat.get("username"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(from) = msg.get("from") {
            source.user_id = from.get("id").map(|v| v.to_string());
            source.user_name = from
                .get("username")
                .or_else(|| from.get("first_name"))
                .and_then(Value::as_str)
                .map(str::to_string);
            source.is_bot = from.get("is_bot").and_then(Value::as_bool).unwrap_or(false);
        }
        if let Some(tid) = msg.get("message_thread_id") {
            source.thread_id = Some(tid.to_string());
        }
        let message_id = msg
            .get("message_id")
            .map(|v| v.to_string())
            .unwrap_or_else(|| "0".to_string());
        source.message_id = Some(message_id.clone());

        let message_type = if text.starts_with('/') {
            MessageType::Command
        } else if has_photo {
            MessageType::Image
        } else if has_document {
            MessageType::Document
        } else if has_audio {
            MessageType::Audio
        } else {
            MessageType::Text
        };
        Some(MessageEvent {
            message_id,
            text,
            message_type,
            source,
            metadata: HashMap::new(),
            attachments: Vec::new(),
        })
    }

    async fn send_single_chunk(
        &self,
        chat_id: &str,
        chunk: &str,
        thread_id: Option<&str>,
        parse_mode: Option<&str>,
    ) -> Result<(u16, Value), String> {
        let mut payload = json!({
            "chat_id": chat_id,
            "text": chunk,
        });
        if let Some(tid) = thread_id
            && let Ok(n) = tid.parse::<i64>()
        {
            payload["message_thread_id"] = json!(n);
        }
        if let Some(pm) = parse_mode {
            payload["parse_mode"] = json!(pm);
        }
        let resp = self
            .client
            .post(self.endpoint("sendMessage"))
            .json(&payload)
            .send()
            .await
            .map_err(|e| sanitize_error_text(&format!("telegram sendMessage failed: {e}")))?;
        let status = resp.status().as_u16();
        let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
        Ok((status, val))
    }
}

fn sanitize_filename(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file.bin");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        "file.bin".to_string()
    } else {
        trimmed.chars().take(120).collect()
    }
}

fn infer_mime_from_path(path: &Path, default_mime: &str) -> String {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg".to_string(),
        Some("png") => "image/png".to_string(),
        Some("webp") => "image/webp".to_string(),
        Some("gif") => "image/gif".to_string(),
        Some("pdf") => "application/pdf".to_string(),
        Some("csv") => "text/csv".to_string(),
        Some("txt") => "text/plain".to_string(),
        Some("md") => "text/markdown".to_string(),
        Some("json") => "application/json".to_string(),
        Some("ogg" | "oga") => "audio/ogg".to_string(),
        Some("mp3") => "audio/mpeg".to_string(),
        Some("wav") => "audio/wav".to_string(),
        _ => default_mime.to_string(),
    }
}

#[async_trait]
impl PlatformAdapter for TelegramAdapter {
    fn platform(&self) -> Platform {
        Platform::Telegram
    }

    fn max_message_length(&self) -> usize {
        4096
    }

    fn uses_utf16_length(&self) -> bool {
        true
    }

    fn is_polling_adapter(&self) -> bool {
        true
    }

    async fn poll_inbound(&self, timeout_secs: u64) -> Result<Vec<MessageEvent>, String> {
        self.poll_updates(timeout_secs).await
    }

    async fn connect(&self) -> Result<(), String> {
        let resp = self
            .client
            .get(self.endpoint("getMe"))
            .send()
            .await
            .map_err(|e| sanitize_error_text(&format!("telegram getMe failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(format!("telegram getMe returned HTTP {}", resp.status()));
        }
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), String> {
        Ok(())
    }

    async fn send(
        &self,
        chat_id: &str,
        content: &str,
        metadata: Option<&Value>,
    ) -> Result<SendResult, String> {
        let thread_id = metadata.and_then(|m| {
            m.get("message_thread_id")
                .or_else(|| m.get("thread_id"))
                .and_then(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .or_else(|| Some(v.to_string()))
                })
        });
        let parse_mode = metadata
            .and_then(|m| m.get("parse_mode").and_then(Value::as_str))
            .unwrap_or("HTML");

        let safe_content = if content.trim().is_empty() {
            "(no response text)"
        } else {
            content
        };
        let chunks = self.chunk_message(safe_content);
        let mut last_msg_id = None;

        for chunk in chunks {
            let (status, val) = self
                .send_single_chunk(chat_id, &chunk, thread_id.as_deref(), Some(parse_mode))
                .await?;
            let final_val =
                if status == 400 || val.get("ok").and_then(Value::as_bool) == Some(false) {
                    // Automatic plain-text fallback when HTML/Markdown entity parsing fails.
                    let (_, fallback_val) = self
                        .send_single_chunk(chat_id, &chunk, thread_id.as_deref(), None)
                        .await?;
                    fallback_val
                } else {
                    val
                };
            if final_val.get("ok").and_then(Value::as_bool) == Some(false) {
                let err = final_val
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("telegram sendMessage rejected");
                return Ok(SendResult::err(err));
            }
            if let Some(mid) = final_val
                .get("result")
                .and_then(|r| r.get("message_id"))
                .map(|v| v.to_string())
            {
                last_msg_id = Some(mid);
            }
        }

        Ok(SendResult {
            success: true,
            message_id: last_msg_id,
            error: None,
        })
    }

    async fn send_typing(&self, chat_id: &str) -> Result<(), String> {
        let _ = self
            .client
            .post(self.endpoint("sendChatAction"))
            .json(&json!({ "chat_id": chat_id, "action": "typing" }))
            .send()
            .await
            .map_err(|e| sanitize_error_text(&format!("telegram sendChatAction failed: {e}")))?;
        Ok(())
    }
}
