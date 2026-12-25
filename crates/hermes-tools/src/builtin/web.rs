//! Core `web` toolset: `web_search` and `web_extract` with HTML-to-markdown/text extraction
//! and automatic loopback proxy bypass for local test servers.

use std::sync::OnceLock;
use std::time::Duration;

use async_trait::async_trait;
use hermes_types::Result;
use hermes_types::traits::{Tool, ToolContext};
use hermes_types::wire::{ToolDefinition, ToolResult};
use regex::Regex;
use serde_json::{Value, json};

use crate::mcp::http::is_loopback_url;

const MAX_EXTRACT_CHARS: usize = 32_000;

fn build_web_client(url: &str) -> std::result::Result<reqwest::Client, reqwest::Error> {
    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("hermes-rs/1.0.6");
    if is_loopback_url(url) {
        builder = builder.no_proxy();
    }
    builder.build()
}

/// Convert HTML into clean, readable plain text / lightweight markdown.
pub fn html_to_markdown_text(html: &str) -> String {
    static SCRIPT_RE: OnceLock<Regex> = OnceLock::new();
    static STYLE_RE: OnceLock<Regex> = OnceLock::new();
    static BLOCK_RE: OnceLock<Regex> = OnceLock::new();
    static HEADING_RE: OnceLock<Regex> = OnceLock::new();
    static TAG_RE: OnceLock<Regex> = OnceLock::new();
    static MULTI_NL_RE: OnceLock<Regex> = OnceLock::new();

    #[allow(clippy::expect_used)]
    let script_re = SCRIPT_RE.get_or_init(|| {
        Regex::new(r"(?is)<(?:script|style|noscript)[^>]*>.*?</(?:script|style|noscript)>")
            .expect("valid regex")
    });
    #[allow(clippy::expect_used)]
    let heading_re = HEADING_RE
        .get_or_init(|| Regex::new(r"(?is)<h([1-6])[^>]*>(.*?)</h[1-6]>").expect("valid regex"));
    #[allow(clippy::expect_used)]
    let block_re = BLOCK_RE.get_or_init(|| {
        Regex::new(r"(?i)</?(?:p|div|br|li|tr|section|article|blockquote|hr)[^>]*>")
            .expect("valid regex")
    });
    #[allow(clippy::expect_used)]
    let tag_re = TAG_RE.get_or_init(|| Regex::new(r"(?s)<[^>]+>").expect("valid regex"));
    #[allow(clippy::expect_used)]
    let style_ws =
        STYLE_RE.get_or_init(|| Regex::new(r"[ \t\r\f\v]+").expect("valid whitespace regex"));
    #[allow(clippy::expect_used)]
    let multi_nl = MULTI_NL_RE.get_or_init(|| Regex::new(r"\n{3,}").expect("valid nl regex"));

    let stripped = script_re.replace_all(html, " ");
    let with_headings = heading_re.replace_all(&stripped, |caps: &regex::Captures<'_>| {
        let level: usize = caps[1].parse().unwrap_or(1).clamp(1, 6);
        let hashes = "#".repeat(level);
        format!("\n{hashes} {}\n", caps[2].trim())
    });
    let with_blocks = block_re.replace_all(&with_headings, "\n");
    let no_tags = tag_re.replace_all(&with_blocks, "");
    let decoded = no_tags
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ");

    let normalized_lines: Vec<String> = decoded
        .lines()
        .map(|l| style_ws.replace_all(l.trim(), " ").to_string())
        .collect();
    multi_nl
        .replace_all(&normalized_lines.join("\n"), "\n\n")
        .trim()
        .to_string()
}

/// `web_search` tool supporting SearXNG JSON API, Tavily, or DuckDuckGo HTML fallback.
pub struct WebSearchTool {
    search_base_url: Option<String>,
}

impl WebSearchTool {
    pub fn new(search_base_url: Option<String>) -> Self {
        Self { search_base_url }
    }
}

#[async_trait]
impl Tool for WebSearchTool {
    fn name(&self) -> &str {
        "web_search"
    }

    fn toolset(&self) -> &str {
        "web"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "web_search".to_string(),
            description:
                "Search the web and return ranked results with titles, URLs, and snippets."
                    .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query" },
                    "limit": { "type": "integer", "description": "Maximum number of results (default 5)" }
                },
                "required": ["query"]
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolResult> {
        let Some(query) = args
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(ToolResult::error("missing required parameter `query`"));
        };
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(5)
            .clamp(1, 20) as usize;

        // Priority 1: Explicit search_base_url (test / SearXNG) or SEARXNG_URL env.
        let searxng = self
            .search_base_url
            .clone()
            .or_else(|| std::env::var("SEARXNG_URL").ok().filter(|s| !s.is_empty()));

        if let Some(base) = searxng {
            let url = format!("{}/search", base.trim_end_matches('/'));
            let client = match build_web_client(&url) {
                Ok(c) => c,
                Err(e) => return Ok(ToolResult::error(format!("HTTP client error: {e}"))),
            };
            let resp = match client
                .get(&url)
                .query(&[("q", query), ("format", "json")])
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => return Ok(ToolResult::error(format!("web_search request failed: {e}"))),
            };
            if !resp.status().is_success() {
                return Ok(ToolResult::error(format!(
                    "web_search returned HTTP {}",
                    resp.status().as_u16()
                )));
            }
            let body: Value = match resp.json().await {
                Ok(v) => v,
                Err(e) => return Ok(ToolResult::error(format!("invalid search JSON: {e}"))),
            };
            let results: Vec<Value> = body
                .get("results")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .take(limit)
                        .map(|item| {
                            json!({
                                "title": item.get("title").and_then(Value::as_str).unwrap_or(""),
                                "url": item.get("url").and_then(Value::as_str).unwrap_or(""),
                                "snippet": item.get("content")
                                    .or_else(|| item.get("snippet"))
                                    .and_then(Value::as_str)
                                    .unwrap_or(""),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            return Ok(ToolResult::text(
                json!({ "query": query, "results": results }).to_string(),
            ));
        }

        // Priority 2: Tavily API if TAVILY_API_KEY is configured.
        if let Ok(api_key) = std::env::var("TAVILY_API_KEY")
            && !api_key.trim().is_empty()
        {
            let url = "https://api.tavily.com/search";
            let client = match build_web_client(url) {
                Ok(c) => c,
                Err(e) => return Ok(ToolResult::error(format!("HTTP client error: {e}"))),
            };
            let resp = match client
                .post(url)
                .json(&json!({
                    "api_key": api_key,
                    "query": query,
                    "max_results": limit,
                }))
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => return Ok(ToolResult::error(format!("Tavily search failed: {e}"))),
            };
            let body: Value = match resp.json().await {
                Ok(v) => v,
                Err(e) => return Ok(ToolResult::error(format!("invalid Tavily JSON: {e}"))),
            };
            return Ok(ToolResult::text(
                json!({
                    "query": query,
                    "results": body.get("results").cloned().unwrap_or_else(|| json!([])),
                })
                .to_string(),
            ));
        }

        // Priority 3: Keyless DuckDuckGo HTML fallback.
        let url = "https://html.duckduckgo.com/html/";
        let client = match build_web_client(url) {
            Ok(c) => c,
            Err(e) => return Ok(ToolResult::error(format!("HTTP client error: {e}"))),
        };
        let resp = match client.get(url).query(&[("q", query)]).send().await {
            Ok(r) => r,
            Err(e) => return Ok(ToolResult::error(format!("web_search request failed: {e}"))),
        };
        let html = resp.text().await.unwrap_or_default();
        let text = html_to_markdown_text(&html);
        Ok(ToolResult::text(
            json!({
                "query": query,
                "content": text.chars().take(8000).collect::<String>(),
            })
            .to_string(),
        ))
    }
}

/// `web_extract` tool: fetch one or more URLs and extract readable text/markdown.
pub struct WebExtractTool;

#[async_trait]
impl Tool for WebExtractTool {
    fn name(&self) -> &str {
        "web_extract"
    }

    fn toolset(&self) -> &str {
        "web"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "web_extract".to_string(),
            description: "Fetch web pages and extract clean markdown/text content.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "urls": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "List of URLs to fetch and extract"
                    },
                    "url": { "type": "string", "description": "Single URL to fetch and extract" }
                }
            }),
        }
    }

    fn is_parallel_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolResult> {
        let mut urls: Vec<String> = Vec::new();
        if let Some(arr) = args.get("urls").and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    urls.push(s.to_string());
                }
            }
        }
        if let Some(single) = args.get("url").and_then(Value::as_str) {
            urls.push(single.to_string());
        }
        if urls.is_empty() {
            return Ok(ToolResult::error(
                "missing required parameter `urls` (or `url`)",
            ));
        }

        let mut results = Vec::new();
        for url in urls {
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                results.push(json!({
                    "url": url,
                    "error": "only http:// and https:// URLs are supported",
                }));
                continue;
            }
            let client = match build_web_client(&url) {
                Ok(c) => c,
                Err(e) => {
                    results.push(json!({ "url": url, "error": e.to_string() }));
                    continue;
                }
            };
            match client.get(&url).send().await {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let ct = resp
                        .headers()
                        .get(reqwest::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    let body = resp.text().await.unwrap_or_default();
                    let extracted = if ct.contains("html") || body.contains("<html") {
                        html_to_markdown_text(&body)
                    } else {
                        body
                    };
                    let truncated = extracted.chars().count() > MAX_EXTRACT_CHARS;
                    let content: String = extracted.chars().take(MAX_EXTRACT_CHARS).collect();
                    results.push(json!({
                        "url": url,
                        "status": status,
                        "content": content,
                        "truncated": truncated,
                    }));
                }
                Err(e) => {
                    results.push(json!({ "url": url, "error": e.to_string() }));
                }
            }
        }

        Ok(ToolResult::text(json!({ "results": results }).to_string()))
    }
}
