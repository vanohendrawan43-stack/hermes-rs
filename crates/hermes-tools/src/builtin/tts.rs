//! `tts` toolset: `text_to_speech` supporting OpenAI `/audio/speech` and ElevenLabs
//! with audio artifact persistence and loopback proxy bypass.

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use hermes_types::Result;
use hermes_types::traits::{Tool, ToolContext};
use hermes_types::wire::{ToolDefinition, ToolResult};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::mcp::http::is_loopback_url;

/// `text_to_speech` tool: synthesize speech audio and save to disk.
pub struct TextToSpeechTool {
    base_url: Option<String>,
    api_key: Option<String>,
    output_dir: PathBuf,
}

impl TextToSpeechTool {
    pub fn new(base_url: Option<String>, api_key: Option<String>, output_dir: PathBuf) -> Self {
        Self {
            base_url,
            api_key,
            output_dir,
        }
    }
}

#[async_trait]
impl Tool for TextToSpeechTool {
    fn name(&self) -> &str {
        "text_to_speech"
    }

    fn toolset(&self) -> &str {
        "tts"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "text_to_speech".to_string(),
            description: "Convert text to speech audio (MP3/WAV) using OpenAI or ElevenLabs TTS and save to disk.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "Text to synthesize" },
                    "provider": { "type": "string", "enum": ["openai", "elevenlabs"], "description": "TTS provider (default 'openai')" },
                    "voice": { "type": "string", "description": "Voice ID or name (default 'alloy')" },
                    "model": { "type": "string", "description": "TTS model (default 'gpt-4o-mini-tts')" }
                },
                "required": ["text"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolResult> {
        let Some(text) = args
            .get("text")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        else {
            return Ok(ToolResult::error("missing required parameter `text`"));
        };
        let provider = args
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("openai");
        let voice = args.get("voice").and_then(Value::as_str).unwrap_or("alloy");
        let model = args
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("gpt-4o-mini-tts");

        let (url, body, is_elevenlabs) = if provider.eq_ignore_ascii_case("elevenlabs") {
            let base = self
                .base_url
                .clone()
                .unwrap_or_else(|| "https://api.elevenlabs.io".to_string());
            (
                format!("{}/v1/text-to-speech/{voice}", base.trim_end_matches('/')),
                json!({ "text": text, "model_id": model }),
                true,
            )
        } else {
            let base = self
                .base_url
                .clone()
                .or_else(|| {
                    std::env::var("OPENAI_BASE_URL")
                        .ok()
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or_else(|| "https://api.openai.com/v1".to_string());
            (
                format!("{}/audio/speech", base.trim_end_matches('/')),
                json!({ "model": model, "voice": voice, "input": text, "response_format": "mp3" }),
                false,
            )
        };

        let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(60));
        if is_loopback_url(&url) {
            builder = builder.no_proxy();
        }
        let client = match builder.build() {
            Ok(c) => c,
            Err(e) => return Ok(ToolResult::error(e.to_string())),
        };

        let api_key = self
            .api_key
            .clone()
            .or_else(|| {
                if is_elevenlabs {
                    std::env::var("ELEVENLABS_API_KEY").ok()
                } else {
                    std::env::var("OPENAI_API_KEY").ok()
                }
            })
            .unwrap_or_default();

        let mut req = client.post(&url).json(&body);
        if !api_key.is_empty() {
            if is_elevenlabs {
                req = req.header("xi-api-key", api_key);
            } else {
                req = req.bearer_auth(api_key);
            }
        }

        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => return Ok(ToolResult::error(format!("text_to_speech failed: {e}"))),
        };
        if !resp.status().is_success() {
            return Ok(ToolResult::error(format!(
                "text_to_speech returned HTTP {}",
                resp.status().as_u16()
            )));
        }
        let bytes = match resp.bytes().await {
            Ok(b) => b,
            Err(e) => {
                return Ok(ToolResult::error(format!(
                    "failed to read audio bytes: {e}"
                )));
            }
        };

        std::fs::create_dir_all(&self.output_dir)?;
        let out_path = self.output_dir.join(format!(
            "tts_{}.mp3",
            &Uuid::new_v4().simple().to_string()[..8]
        ));
        std::fs::write(&out_path, &bytes)?;

        Ok(ToolResult::text(
            json!({
                "status": "ok",
                "provider": provider,
                "path": out_path.to_string_lossy(),
                "bytes": bytes.len(),
            })
            .to_string(),
        ))
    }
}
