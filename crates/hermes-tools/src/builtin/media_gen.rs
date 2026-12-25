//! `image_gen` & `video_gen` toolsets: `image_generate` and `video_generate`
//! with OpenAI/FAL-compatible HTTP endpoints, artifact saving, and loopback proxy bypass.

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use hermes_types::Result;
use hermes_types::traits::{Tool, ToolContext};
use hermes_types::wire::{ToolDefinition, ToolResult};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::mcp::http::is_loopback_url;

fn media_http_client(url: &str) -> std::result::Result<reqwest::Client, reqwest::Error> {
    let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(120));
    if is_loopback_url(url) {
        builder = builder.no_proxy();
    }
    builder.build()
}

/// `image_generate` tool: generate an image via HTTP API and save artifact locally.
pub struct ImageGenerateTool {
    base_url: Option<String>,
    api_key: Option<String>,
    output_dir: PathBuf,
}

impl ImageGenerateTool {
    pub fn new(base_url: Option<String>, api_key: Option<String>, output_dir: PathBuf) -> Self {
        Self {
            base_url,
            api_key,
            output_dir,
        }
    }
}

#[async_trait]
impl Tool for ImageGenerateTool {
    fn name(&self) -> &str {
        "image_generate"
    }

    fn toolset(&self) -> &str {
        "image_gen"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "image_generate".to_string(),
            description:
                "Generate an image from a text prompt and save the resulting PNG artifact."
                    .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "prompt": { "type": "string", "description": "Image generation prompt" },
                    "size": { "type": "string", "description": "Image dimensions (default '1024x1024')" },
                    "model": { "type": "string", "description": "Model name (default 'gpt-image-1')" }
                },
                "required": ["prompt"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolResult> {
        let Some(prompt) = args
            .get("prompt")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        else {
            return Ok(ToolResult::error("missing required parameter `prompt`"));
        };
        let size = args
            .get("size")
            .and_then(Value::as_str)
            .unwrap_or("1024x1024");
        let model = args
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("gpt-image-1");

        let base = self
            .base_url
            .clone()
            .or_else(|| {
                std::env::var("OPENAI_BASE_URL")
                    .ok()
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| "https://api.openai.com/v1".to_string());
        let api_key = self
            .api_key
            .clone()
            .or_else(|| std::env::var("OPENAI_API_KEY").ok())
            .unwrap_or_default();

        let url = format!("{}/images/generations", base.trim_end_matches('/'));
        let client = match media_http_client(&url) {
            Ok(c) => c,
            Err(e) => return Ok(ToolResult::error(e.to_string())),
        };

        let mut req = client.post(&url).json(&json!({
            "model": model,
            "prompt": prompt,
            "size": size,
            "response_format": "b64_json",
        }));
        if !api_key.is_empty() {
            req = req.bearer_auth(api_key);
        }

        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => return Ok(ToolResult::error(format!("image_generate failed: {e}"))),
        };
        if !resp.status().is_success() {
            return Ok(ToolResult::error(format!(
                "image_generate returned HTTP {}",
                resp.status().as_u16()
            )));
        }
        let body: Value = match resp.json().await {
            Ok(v) => v,
            Err(e) => return Ok(ToolResult::error(format!("invalid response JSON: {e}"))),
        };

        let first = body
            .get("data")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first());
        if let Some(b64) = first
            .and_then(|item| item.get("b64_json"))
            .and_then(Value::as_str)
        {
            let bytes = match base64::engine::general_purpose::STANDARD.decode(b64) {
                Ok(b) => b,
                Err(e) => return Ok(ToolResult::error(format!("invalid base64 image: {e}"))),
            };
            std::fs::create_dir_all(&self.output_dir)?;
            let out_path = self.output_dir.join(format!(
                "img_{}.png",
                &Uuid::new_v4().simple().to_string()[..8]
            ));
            std::fs::write(&out_path, &bytes)?;
            return Ok(ToolResult::text(
                json!({
                    "status": "ok",
                    "path": out_path.to_string_lossy(),
                    "bytes": bytes.len(),
                })
                .to_string(),
            ));
        }

        let image_url = first
            .and_then(|item| item.get("url"))
            .and_then(Value::as_str)
            .unwrap_or("");
        Ok(ToolResult::text(
            json!({
                "status": "ok",
                "url": image_url,
            })
            .to_string(),
        ))
    }
}

/// `video_generate` tool: generate a video from text or image via HTTP API.
pub struct VideoGenerateTool {
    base_url: Option<String>,
    api_key: Option<String>,
    output_dir: PathBuf,
}

impl VideoGenerateTool {
    pub fn new(base_url: Option<String>, api_key: Option<String>, output_dir: PathBuf) -> Self {
        Self {
            base_url,
            api_key,
            output_dir,
        }
    }
}

#[async_trait]
impl Tool for VideoGenerateTool {
    fn name(&self) -> &str {
        "video_generate"
    }

    fn toolset(&self) -> &str {
        "video_gen"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "video_generate".to_string(),
            description: "Generate a video from a text prompt (and optional reference image_url) and save the artifact.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "prompt": { "type": "string", "description": "Video generation prompt" },
                    "image_url": { "type": "string", "description": "Optional starting image URL" },
                    "duration": { "type": "integer", "description": "Duration in seconds (default 5)" }
                },
                "required": ["prompt"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolResult> {
        let Some(prompt) = args
            .get("prompt")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        else {
            return Ok(ToolResult::error("missing required parameter `prompt`"));
        };
        let duration = args.get("duration").and_then(Value::as_u64).unwrap_or(5);
        let base = self
            .base_url
            .clone()
            .or_else(|| std::env::var("XAI_BASE_URL").ok().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| "https://api.x.ai/v1".to_string());
        let api_key = self
            .api_key
            .clone()
            .or_else(|| std::env::var("XAI_API_KEY").ok())
            .unwrap_or_default();

        let url = format!("{}/videos/generations", base.trim_end_matches('/'));
        let client = match media_http_client(&url) {
            Ok(c) => c,
            Err(e) => return Ok(ToolResult::error(e.to_string())),
        };
        let mut payload = json!({ "prompt": prompt, "duration": duration });
        if let Some(img) = args.get("image_url").and_then(Value::as_str) {
            payload["image_url"] = json!(img);
        }
        let mut req = client.post(&url).json(&payload);
        if !api_key.is_empty() {
            req = req.bearer_auth(api_key);
        }

        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => return Ok(ToolResult::error(format!("video_generate failed: {e}"))),
        };
        if !resp.status().is_success() {
            return Ok(ToolResult::error(format!(
                "video_generate returned HTTP {}",
                resp.status().as_u16()
            )));
        }
        let body: Value = match resp.json().await {
            Ok(v) => v,
            Err(e) => return Ok(ToolResult::error(format!("invalid response JSON: {e}"))),
        };

        if let Some(b64) = body.get("b64_mp4").and_then(Value::as_str)
            && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64)
        {
            std::fs::create_dir_all(&self.output_dir)?;
            let out_path = self.output_dir.join(format!(
                "vid_{}.mp4",
                &Uuid::new_v4().simple().to_string()[..8]
            ));
            std::fs::write(&out_path, &bytes)?;
            return Ok(ToolResult::text(
                json!({
                    "status": "ok",
                    "path": out_path.to_string_lossy(),
                    "bytes": bytes.len(),
                })
                .to_string(),
            ));
        }

        Ok(ToolResult::text(
            json!({
                "status": "ok",
                "video_url": body.get("url").or_else(|| body.get("video_url")).cloned().unwrap_or(Value::Null),
                "id": body.get("id").cloned().unwrap_or(Value::Null),
            })
            .to_string(),
        ))
    }
}
