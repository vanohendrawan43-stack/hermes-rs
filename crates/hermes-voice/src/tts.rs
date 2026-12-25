//! Pluggable Text-to-Speech (`TtsEngine`) trait, `HttpTtsEngine`, and `PiperCliTtsEngine`.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use uuid::Uuid;

use crate::stt::is_loopback;
use crate::{VoiceError, VoiceResult};

/// Synthesized audio payload returned by a `TtsEngine`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TtsAudio {
    pub bytes: Vec<u8>,
    pub content_type: String,
}

/// Pluggable asynchronous Text-to-Speech engine.
#[async_trait]
pub trait TtsEngine: Send + Sync {
    fn name(&self) -> &str;
    async fn synthesize(&self, text: &str) -> VoiceResult<TtsAudio>;
}

/// Supported HTTP TTS wire providers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpTtsProvider {
    OpenAi { model: String, voice: String },
    ElevenLabs { voice_id: String },
}

/// HTTP TTS client supporting OpenAI `/v1/audio/speech` and ElevenLabs `/v1/text-to-speech/{voice}`.
#[derive(Debug, Clone)]
pub struct HttpTtsEngine {
    client: reqwest::Client,
    endpoint_url: String,
    api_key: Option<String>,
    provider: HttpTtsProvider,
}

impl HttpTtsEngine {
    pub fn new(
        base_url: impl Into<String>,
        api_key: Option<String>,
        provider: HttpTtsProvider,
    ) -> VoiceResult<Self> {
        let base = base_url.into();
        let trimmed = base.trim_end_matches('/');
        let endpoint_url = match &provider {
            HttpTtsProvider::OpenAi { .. } => {
                if trimmed.ends_with("/audio/speech") {
                    trimmed.to_string()
                } else if trimmed.ends_with("/v1") {
                    format!("{trimmed}/audio/speech")
                } else {
                    format!("{trimmed}/v1/audio/speech")
                }
            }
            HttpTtsProvider::ElevenLabs { voice_id } => {
                if trimmed.ends_with("/v1") {
                    format!("{trimmed}/text-to-speech/{voice_id}")
                } else {
                    format!("{trimmed}/v1/text-to-speech/{voice_id}")
                }
            }
        };

        let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(60));
        if is_loopback(&endpoint_url) {
            builder = builder.no_proxy();
        }
        let client = builder
            .build()
            .map_err(|e| VoiceError::Tts(format!("http client: {e}")))?;

        Ok(Self {
            client,
            endpoint_url,
            api_key,
            provider,
        })
    }
}

#[async_trait]
impl TtsEngine for HttpTtsEngine {
    fn name(&self) -> &str {
        match self.provider {
            HttpTtsProvider::OpenAi { .. } => "http_openai_tts",
            HttpTtsProvider::ElevenLabs { .. } => "http_elevenlabs_tts",
        }
    }

    async fn synthesize(&self, text: &str) -> VoiceResult<TtsAudio> {
        let mut req = match &self.provider {
            HttpTtsProvider::OpenAi { model, voice } => {
                let mut r = self.client.post(&self.endpoint_url).json(&json!({
                    "model": model,
                    "voice": voice,
                    "input": text,
                    "response_format": "wav",
                }));
                if let Some(ref key) = self.api_key
                    && !key.trim().is_empty()
                {
                    r = r.bearer_auth(key);
                }
                r
            }
            HttpTtsProvider::ElevenLabs { .. } => {
                let mut r = self.client.post(&self.endpoint_url).json(&json!({
                    "text": text,
                    "model_id": "eleven_monolingual_v1",
                }));
                if let Some(ref key) = self.api_key
                    && !key.trim().is_empty()
                {
                    r = r.header("xi-api-key", key);
                }
                r
            }
        };

        req = req.header("accept", "audio/wav, audio/mpeg, */*");
        let resp = req
            .send()
            .await
            .map_err(|e| VoiceError::Tts(format!("TTS HTTP request failed: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let err_body = resp.text().await.unwrap_or_default();
            return Err(VoiceError::Tts(format!("TTS HTTP {status}: {err_body}")));
        }

        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("audio/wav")
            .to_string();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| VoiceError::Tts(format!("TTS body read: {e}")))?
            .to_vec();

        Ok(TtsAudio {
            bytes,
            content_type,
        })
    }
}

/// Local Piper TTS CLI engine (`piper --model <onnx> --output_file <wav>`) with `kill_on_drop(true)`.
#[derive(Debug, Clone)]
pub struct PiperCliTtsEngine {
    binary_path: PathBuf,
    model_path: PathBuf,
}

impl PiperCliTtsEngine {
    pub fn new(binary_path: impl Into<PathBuf>, model_path: impl Into<PathBuf>) -> Self {
        Self {
            binary_path: binary_path.into(),
            model_path: model_path.into(),
        }
    }
}

#[async_trait]
impl TtsEngine for PiperCliTtsEngine {
    fn name(&self) -> &str {
        "cli_piper"
    }

    async fn synthesize(&self, text: &str) -> VoiceResult<TtsAudio> {
        let tmp_wav =
            std::env::temp_dir().join(format!("hermes_tts_{}.wav", Uuid::new_v4().simple()));

        let mut child = Command::new(&self.binary_path)
            .args([
                "--model",
                &self.model_path.to_string_lossy(),
                "--output_file",
                &tmp_wav.to_string_lossy(),
            ])
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| VoiceError::Tts(format!("piper spawn failed: {e}")))?;

        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes()).await;
            let _ = stdin.shutdown().await;
        }

        let out = child
            .wait_with_output()
            .await
            .map_err(|e| VoiceError::Tts(format!("piper wait failed: {e}")))?;
        if !out.status.success() {
            let _ = tokio::fs::remove_file(&tmp_wav).await;
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(VoiceError::Tts(format!(
                "piper exited {}: {}",
                out.status,
                err.trim()
            )));
        }

        let bytes = tokio::fs::read(&tmp_wav).await?;
        let _ = tokio::fs::remove_file(&tmp_wav).await;

        Ok(TtsAudio {
            bytes,
            content_type: "audio/wav".to_string(),
        })
    }
}
