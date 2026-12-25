//! `vision` and `video` toolsets: `vision_analyze` and `video_analyze`
//! backed by `AuxiliaryLlm` multimodal messages (local file -> base64 data URI, URL, or data URI).

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine;
use hermes_types::Result;
use hermes_types::traits::{AuxiliaryLlm, AuxiliaryLlmRequest, Tool, ToolContext};
use hermes_types::wire::{
    ContentPart, ImageUrl, Message, MessageContent, ToolDefinition, ToolResult,
};
use serde_json::{Value, json};

fn mime_from_path(path: &Path, fallback: &str) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        _ => match fallback {
            "video/mp4" => "video/mp4",
            _ => "image/png",
        },
    }
}

fn resolve_media_url(
    source: &str,
    cwd: &Path,
    default_mime: &str,
) -> std::result::Result<String, String> {
    let trimmed = source.trim();
    if trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("data:")
    {
        return Ok(trimmed.to_string());
    }
    let path = if Path::new(trimmed).is_absolute() {
        Path::new(trimmed).to_path_buf()
    } else {
        cwd.join(trimmed)
    };
    let bytes = std::fs::read(&path)
        .map_err(|e| format!("failed to read media file '{}': {e}", path.display()))?;
    let mime = mime_from_path(&path, default_mime);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(format!("data:{mime};base64,{b64}"))
}

/// `vision_analyze` tool: inspect an image via `AuxiliaryLlm`.
pub struct VisionAnalyzeTool {
    auxiliary_llm: Option<Arc<dyn AuxiliaryLlm>>,
}

impl VisionAnalyzeTool {
    pub fn new(auxiliary_llm: Option<Arc<dyn AuxiliaryLlm>>) -> Self {
        Self { auxiliary_llm }
    }
}

#[async_trait]
impl Tool for VisionAnalyzeTool {
    fn name(&self) -> &str {
        "vision_analyze"
    }

    fn toolset(&self) -> &str {
        "vision"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "vision_analyze".to_string(),
            description:
                "Analyze an image (local path, URL, or data URI) and answer a question about it."
                    .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "image_url": { "type": "string", "description": "Image path, URL, or base64 data URI" },
                    "question": { "type": "string", "description": "Question or analysis prompt (default: describe the image)" }
                },
                "required": ["image_url"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolResult> {
        let Some(aux) = &self.auxiliary_llm else {
            return Ok(ToolResult::error(
                "vision_analyze requires an AuxiliaryLlm provider",
            ));
        };
        let Some(src) = args
            .get("image_url")
            .or_else(|| args.get("path"))
            .and_then(Value::as_str)
        else {
            return Ok(ToolResult::error("missing required parameter `image_url`"));
        };
        let question = args
            .get("question")
            .and_then(Value::as_str)
            .unwrap_or("Describe this image in detail.");

        let media_url = match resolve_media_url(src, &ctx.cwd, "image/png") {
            Ok(u) => u,
            Err(e) => return Ok(ToolResult::error(e)),
        };

        let mut user_msg = Message::user("");
        user_msg.content = Some(MessageContent::Parts(vec![
            ContentPart::Text {
                text: question.to_string(),
            },
            ContentPart::ImageUrl {
                image_url: ImageUrl {
                    url: media_url,
                    detail: Some("auto".to_string()),
                },
            },
        ]));

        let reply = aux
            .call_llm(AuxiliaryLlmRequest {
                task: "vision_analyze".to_string(),
                messages: vec![user_msg],
                model_override: None,
                temperature: Some(0.1),
                max_tokens: Some(1024),
            })
            .await?;

        let analysis = reply.content.map(|c| c.as_text()).unwrap_or_default();
        Ok(ToolResult::text(
            json!({
                "status": "ok",
                "analysis": analysis,
            })
            .to_string(),
        ))
    }
}

/// `video_analyze` tool: analyze a video file or URL via `AuxiliaryLlm`.
pub struct VideoAnalyzeTool {
    auxiliary_llm: Option<Arc<dyn AuxiliaryLlm>>,
}

impl VideoAnalyzeTool {
    pub fn new(auxiliary_llm: Option<Arc<dyn AuxiliaryLlm>>) -> Self {
        Self { auxiliary_llm }
    }
}

#[async_trait]
impl Tool for VideoAnalyzeTool {
    fn name(&self) -> &str {
        "video_analyze"
    }

    fn toolset(&self) -> &str {
        "video"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "video_analyze".to_string(),
            description:
                "Analyze a video (local path, URL, or data URI) and answer a question about it."
                    .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "video_url": { "type": "string", "description": "Video path, URL, or base64 data URI" },
                    "question": { "type": "string", "description": "Question or analysis prompt" }
                },
                "required": ["video_url"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolResult> {
        let Some(aux) = &self.auxiliary_llm else {
            return Ok(ToolResult::error(
                "video_analyze requires an AuxiliaryLlm provider",
            ));
        };
        let Some(src) = args
            .get("video_url")
            .or_else(|| args.get("path"))
            .and_then(Value::as_str)
        else {
            return Ok(ToolResult::error("missing required parameter `video_url`"));
        };
        let question = args
            .get("question")
            .and_then(Value::as_str)
            .unwrap_or("Summarize what happens in this video.");

        let media_url = match resolve_media_url(src, &ctx.cwd, "video/mp4") {
            Ok(u) => u,
            Err(e) => return Ok(ToolResult::error(e)),
        };

        let mut user_msg = Message::user("");
        user_msg.content = Some(MessageContent::Parts(vec![
            ContentPart::Text {
                text: question.to_string(),
            },
            ContentPart::ImageUrl {
                image_url: ImageUrl {
                    url: media_url,
                    detail: None,
                },
            },
        ]));

        let reply = aux
            .call_llm(AuxiliaryLlmRequest {
                task: "video_analyze".to_string(),
                messages: vec![user_msg],
                model_override: None,
                temperature: Some(0.1),
                max_tokens: Some(1024),
            })
            .await?;

        let analysis = reply.content.map(|c| c.as_text()).unwrap_or_default();
        Ok(ToolResult::text(
            json!({
                "status": "ok",
                "analysis": analysis,
            })
            .to_string(),
        ))
    }
}
