//! Pluggable Speech-to-Text (`SttEngine`) trait, `HttpSttEngine`, and `CliWhisperSttEngine`.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use uuid::Uuid;

use crate::audio::{PcmAudio, encode_wav_pcm16};
use crate::{VoiceError, VoiceResult};

/// Transcription result returned by an `SttEngine`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SttTranscript {
    pub text: String,
    pub language: Option<String>,
    pub duration_ms: Option<u64>,
}

/// Pluggable asynchronous Speech-to-Text engine.
#[async_trait]
pub trait SttEngine: Send + Sync {
    fn name(&self) -> &str;
    async fn transcribe(&self, audio: &PcmAudio) -> VoiceResult<SttTranscript>;
}

/// Wire endpoint format for `HttpSttEngine`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpSttFormat {
    /// OpenAI-compatible `POST /v1/audio/transcriptions`
    OpenAiWhisper,
    /// Local `whisper.cpp` server `POST /inference`
    WhisperCppServer,
}

/// HTTP multipart Speech-to-Text client (OpenAI Whisper & local `whisper.cpp` server).
#[derive(Debug, Clone)]
pub struct HttpSttEngine {
    client: reqwest::Client,
    endpoint_url: String,
    api_key: Option<String>,
    model: String,
    format: HttpSttFormat,
}

impl HttpSttEngine {
    pub fn new(
        base_url: impl Into<String>,
        api_key: Option<String>,
        model: impl Into<String>,
        format: HttpSttFormat,
    ) -> VoiceResult<Self> {
        let base = base_url.into();
        let trimmed = base.trim_end_matches('/');
        let endpoint_url = match format {
            HttpSttFormat::OpenAiWhisper => {
                if trimmed.ends_with("/audio/transcriptions") {
                    trimmed.to_string()
                } else if trimmed.ends_with("/v1") {
                    format!("{trimmed}/audio/transcriptions")
                } else {
                    format!("{trimmed}/v1/audio/transcriptions")
                }
            }
            HttpSttFormat::WhisperCppServer => {
                if trimmed.ends_with("/inference") {
                    trimmed.to_string()
                } else {
                    format!("{trimmed}/inference")
                }
            }
        };

        let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(60));
        if is_loopback(&endpoint_url) {
            builder = builder.no_proxy();
        }
        let client = builder
            .build()
            .map_err(|e| VoiceError::Stt(format!("http client: {e}")))?;

        Ok(Self {
            client,
            endpoint_url,
            api_key,
            model: model.into(),
            format,
        })
    }

    /// Transcribe arbitrary raw audio bytes (`.ogg`, `.mp3`, `.wav`, etc.) directly via multipart upload.
    pub async fn transcribe_raw_audio(
        &self,
        bytes: &[u8],
        file_name: &str,
        mime_type: &str,
    ) -> VoiceResult<SttTranscript> {
        let boundary = format!("----hermes-voice-{}", Uuid::new_v4().simple());
        let mut body = Vec::with_capacity(bytes.len() + 512);
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{}\r\n",
                self.model
            )
            .as_bytes(),
        );
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{file_name}\"\r\nContent-Type: {mime_type}\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let mut req = self
            .client
            .post(&self.endpoint_url)
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body);
        if let Some(ref key) = self.api_key
            && !key.trim().is_empty()
        {
            req = req.bearer_auth(key);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| VoiceError::Stt(format!("STT HTTP request failed: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(VoiceError::Stt(format!("STT HTTP {status}: {text}")));
        }

        let raw = resp
            .text()
            .await
            .map_err(|e| VoiceError::Stt(format!("STT response read: {e}")))?;
        let text = if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
            v.get("text")
                .and_then(|t| t.as_str())
                .unwrap_or(&raw)
                .trim()
                .to_string()
        } else {
            raw.trim().to_string()
        };

        Ok(SttTranscript {
            text,
            language: None,
            duration_ms: None,
        })
    }
}

#[async_trait]
impl SttEngine for HttpSttEngine {
    fn name(&self) -> &str {
        match self.format {
            HttpSttFormat::OpenAiWhisper => "http_openai_whisper",
            HttpSttFormat::WhisperCppServer => "http_whisper_cpp",
        }
    }

    async fn transcribe(&self, audio: &PcmAudio) -> VoiceResult<SttTranscript> {
        let wav = encode_wav_pcm16(audio);
        let boundary = format!("----hermes-voice-{}", Uuid::new_v4().simple());
        let body = build_multipart_wav(&boundary, &wav, &self.model);

        let mut req = self
            .client
            .post(&self.endpoint_url)
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body);
        if let Some(ref key) = self.api_key
            && !key.trim().is_empty()
        {
            req = req.bearer_auth(key);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| VoiceError::Stt(format!("STT HTTP request failed: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(VoiceError::Stt(format!("STT HTTP {status}: {text}")));
        }

        let raw = resp
            .text()
            .await
            .map_err(|e| VoiceError::Stt(format!("STT response read: {e}")))?;
        let text = if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
            v.get("text")
                .and_then(|t| t.as_str())
                .unwrap_or(&raw)
                .trim()
                .to_string()
        } else {
            raw.trim().to_string()
        };

        Ok(SttTranscript {
            text,
            language: None,
            duration_ms: Some(audio.duration_ms()),
        })
    }
}

/// Local `whisper-cli` subprocess STT engine with `kill_on_drop(true)` and temp WAV cleanup.
#[derive(Debug, Clone)]
pub struct CliWhisperSttEngine {
    binary_path: PathBuf,
    model_path: PathBuf,
}

impl CliWhisperSttEngine {
    pub fn new(binary_path: impl Into<PathBuf>, model_path: impl Into<PathBuf>) -> Self {
        Self {
            binary_path: binary_path.into(),
            model_path: model_path.into(),
        }
    }
}

#[async_trait]
impl SttEngine for CliWhisperSttEngine {
    fn name(&self) -> &str {
        "cli_whisper"
    }

    async fn transcribe(&self, audio: &PcmAudio) -> VoiceResult<SttTranscript> {
        let wav = encode_wav_pcm16(audio);
        let tmp_path =
            std::env::temp_dir().join(format!("hermes_stt_{}.wav", Uuid::new_v4().simple()));
        tokio::fs::write(&tmp_path, &wav).await?;

        let output = Command::new(&self.binary_path)
            .args([
                "-m",
                &self.model_path.to_string_lossy(),
                "-f",
                &tmp_path.to_string_lossy(),
                "-nt",
            ])
            .kill_on_drop(true)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await;

        let _ = tokio::fs::remove_file(&tmp_path).await;

        let out = output.map_err(|e| VoiceError::Stt(format!("whisper-cli spawn failed: {e}")))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(VoiceError::Stt(format!(
                "whisper-cli exited {}: {}",
                out.status,
                err.trim()
            )));
        }

        Ok(SttTranscript {
            text: String::from_utf8_lossy(&out.stdout).trim().to_string(),
            language: None,
            duration_ms: Some(audio.duration_ms()),
        })
    }
}

fn build_multipart_wav(boundary: &str, wav_bytes: &[u8], model: &str) -> Vec<u8> {
    let mut body = Vec::with_capacity(wav_bytes.len() + 512);
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        b"Content-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\n",
    );
    body.extend_from_slice(b"Content-Type: audio/wav\r\n\r\n");
    body.extend_from_slice(wav_bytes);
    body.extend_from_slice(b"\r\n");

    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(b"Content-Disposition: form-data; name=\"model\"\r\n\r\n");
    body.extend_from_slice(model.as_bytes());
    body.extend_from_slice(b"\r\n");

    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(b"Content-Disposition: form-data; name=\"response_format\"\r\n\r\n");
    body.extend_from_slice(b"json\r\n");

    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    body
}

pub(crate) fn is_loopback(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("://127.0.0.1") || lower.contains("://localhost") || lower.contains("://[::1]")
}
