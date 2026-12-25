#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use aws_smithy_eventstream::frame::write_message_to;
use aws_smithy_types::event_stream::{Header, HeaderValue, Message as EsMessage};
use bytes::Bytes;
use hermes_providers::accumulator::ToolCallAccumulator;
use hermes_providers::anthropic::{
    AnthropicConfig, AnthropicTransport, convert_messages_to_anthropic,
};
use hermes_providers::auth::{CredentialPool, is_anthropic_oauth_token};
use hermes_providers::auxiliary::AuxiliaryClient;
use hermes_providers::bedrock::{BedrockConfig, BedrockTransport};
use hermes_providers::chat_completions::{ChatCompletionsConfig, ChatCompletionsTransport};
use hermes_providers::external_process::{
    extract_tool_calls_from_text, render_tool_bridge_sections,
};
use hermes_providers::registry::{BUNDLED_PROVIDERS, auto_detect_provider, find_provider};
use hermes_providers::responses_api::{
    ResponsesApiConfig, ResponsesApiTransport, bounded_prompt_cache_key,
    cache_scope_from_session_id,
};
use hermes_providers::{CompletionRequest, ProviderTransport};
use hermes_types::traits::{AuxiliaryLlm, AuxiliaryLlmRequest};
use hermes_types::wire::{ApiMode, FinishReason, Message, ToolDefinition};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{header, header_exists, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn encode_bedrock_event(event_type: &str, payload: &serde_json::Value) -> Vec<u8> {
    let msg = EsMessage::new(Bytes::from(serde_json::to_vec(payload).unwrap()))
        .add_header(Header::new(
            ":message-type",
            HeaderValue::String("event".into()),
        ))
        .add_header(Header::new(
            ":event-type",
            HeaderValue::String(event_type.to_owned().into()),
        ))
        .add_header(Header::new(
            ":content-type",
            HeaderValue::String("application/json".into()),
        ));
    let mut out = Vec::new();
    write_message_to(&msg, &mut out).unwrap();
    out
}

#[test]
fn test_all_37_bundled_provider_profiles() {
    // All 37 plugin directories are represented (plus multi-region/variant profiles).
    assert!(BUNDLED_PROVIDERS.len() >= 37);

    let required_canonical = [
        "actual",
        "ai-gateway",
        "alibaba",
        "alibaba-coding-plan",
        "anthropic",
        "arcee",
        "azure-foundry",
        "bedrock",
        "commandcode",
        "custom",
        "deepinfra",
        "deepseek",
        "fireworks",
        "gmi",
        "huggingface",
        "kilocode",
        "kimi-coding",
        "lmstudio",
        "meta-ai",
        "minimax",
        "nebius-token-factory",
        "nous",
        "novita",
        "nvidia",
        "ollama-cloud",
        "openai-codex",
        "opencode-zen",
        "openrouter",
        "qwen-oauth",
        "router",
        "stepfun",
        "tencent-tokenhub",
        "upstage",
        "vertex",
        "xai",
        "xiaomi",
        "zai",
    ];
    for name in required_canonical {
        assert!(
            find_provider(name).is_some(),
            "missing bundled provider profile: {name}"
        );
    }

    // Alias lookups
    assert_eq!(
        find_provider("claude").unwrap().api_mode,
        ApiMode::AnthropicMessages
    );
    assert_eq!(
        find_provider("grok").unwrap().api_mode,
        ApiMode::CodexResponses
    );
    assert_eq!(
        find_provider("aws").unwrap().api_mode,
        ApiMode::BedrockConverse
    );
    assert_eq!(find_provider("ollama").unwrap().name, "custom");

    // Auto-detection priority
    let mut env = HashMap::new();
    env.insert("ANTHROPIC_API_KEY".to_string(), "sk-ant-123".to_string());
    assert_eq!(auto_detect_provider(&env).unwrap().name, "anthropic");
    env.insert("OPENROUTER_API_KEY".to_string(), "sk-or-123".to_string());
    assert_eq!(auto_detect_provider(&env).unwrap().name, "openrouter");
}

#[test]
fn test_tool_call_accumulator_provider_quirks() {
    let mut acc = ToolCallAccumulator::new();

    // 1. Ollama parallel batch reusing raw index 0 for two calls of the SAME tool
    assert_eq!(
        acc.feed(
            Some(0),
            Some("call_1"),
            Some("read_file"),
            Some(r#"{"path":"#),
            Some("gem_sig_1"),
        ),
        Some("read_file".to_string())
    );
    // MiniMax / NVIDIA NIM resends full name on continuation chunk before brackets close -> MUST NOT split!
    assert_eq!(
        acc.feed(
            Some(0),
            Some("call_1_frag"),
            Some("read_file"),
            Some(r#""a.rs"}"#),
            None,
        ),
        None
    );
    // LM Studio / Kimi sends fresh ID on unnamed trailing fragment -> MUST NOT split!
    assert_eq!(
        acc.feed(Some(0), Some("call_1_extra"), None, Some(""), None),
        None
    );

    // Now call_1's JSON brackets are balanced; a fresh ID + name at raw index 0 opens slot 1!
    assert_eq!(
        acc.feed(
            Some(0),
            Some("call_2"),
            Some("read_file"),
            Some(r#"{"path":"b.rs"}"#),
            None,
        ),
        Some("read_file".to_string())
    );

    let calls = acc.materialize();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].function.name, "read_file");
    assert_eq!(calls[0].function.arguments, r#"{"path":"a.rs"}"#);
    assert_eq!(calls[0].thought_signature.as_deref(), Some("gem_sig_1"));
    assert_eq!(calls[1].id, "call_2");
    assert_eq!(calls[1].function.name, "read_file");
    assert_eq!(calls[1].function.arguments, r#"{"path":"b.rs"}"#);
}

#[tokio::test]
async fn test_chat_completions_sse_and_credential_rotation() {
    let server = MockServer::start().await;

    // First key gets 429, triggering CredentialPool rotation to second key
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("authorization", "Bearer key-one"))
        .respond_with(ResponseTemplate::new(429).set_body_string("rate limited"))
        .mount(&server)
        .await;

    let sse_body = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"thinking...\"}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hello \"}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"world\"}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"tc_1\",\"function\":{\"name\":\"search_files\",\"arguments\":\"{\\\"q\\\":\",\"thought_signature\":\"sig_xyz\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"search_files\",\"arguments\":\"\\\"rust\\\"}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":120,\"completion_tokens\":45,\"prompt_tokens_details\":{\"cached_tokens\":80}}}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("authorization", "Bearer key-two"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let pool = Arc::new(CredentialPool::new(vec![
        "key-one".to_string(),
        "key-two".to_string(),
    ]));
    let mut cfg = ChatCompletionsConfig::new(format!("{}/v1", server.uri()), None);
    cfg.credentials = Some(pool);
    let transport = ChatCompletionsTransport::new(cfg).unwrap();

    let req = CompletionRequest::new("openai/gpt-5", vec![Message::user("hi")]);
    // Attempt 1 hits 429 and rotates key-one into cooldown
    let err = transport
        .complete(req.clone(), CancellationToken::new())
        .await
        .unwrap_err();
    assert!(err.is_rate_limited());

    // Attempt 2 automatically uses key-two and succeeds
    let resp = transport
        .complete(req, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(resp.finish_reason, FinishReason::ToolCalls);
    assert_eq!(resp.message.reasoning.as_deref(), Some("thinking..."));
    assert_eq!(
        resp.message.content.as_ref().unwrap().as_text(),
        "Hello world"
    );
    let tcs = resp.message.tool_calls.as_ref().unwrap();
    assert_eq!(tcs.len(), 1);
    assert_eq!(tcs[0].function.name, "search_files");
    assert_eq!(tcs[0].function.arguments, r#"{"q":"rust"}"#);
    assert_eq!(tcs[0].thought_signature.as_deref(), Some("sig_xyz"));
    let u = resp.usage.unwrap();
    assert_eq!(u.input_tokens, 120);
    assert_eq!(u.output_tokens, 45);
    assert_eq!(u.cache_read_tokens, 80);
}

#[tokio::test]
async fn test_anthropic_sse_thinking_replay_and_oauth_unprefix() {
    let server = MockServer::start().await;
    assert!(is_anthropic_oauth_token("sk-ant-oat01-secret"));
    assert!(!is_anthropic_oauth_token("sk-ant-api03-secret"));

    let sse_body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":200,\"cache_read_input_tokens\":150,\"cache_creation_input_tokens\":50}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Let me check.\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig_abc123\"}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"redacted_thinking\",\"data\":\"opaque_blob\"}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"mcp__read_file\",\"input\":{}}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"Cargo.toml\\\"}\"}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":64}}\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(header("authorization", "Bearer sk-ant-oat01-test"))
        .and(header("anthropic-beta", "oauth-2025-04-20"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let cfg = AnthropicConfig::new(server.uri(), "sk-ant-oat01-test");
    let transport = AnthropicTransport::new(cfg).unwrap();

    let mut req =
        CompletionRequest::new("claude-opus-4-6", vec![Message::user("Inspect Cargo.toml")]);
    req.tools.push(ToolDefinition {
        name: "read_file".to_string(),
        description: "Read a file".to_string(),
        parameters: json!({"type": "object"}),
    });

    let resp = transport
        .complete(req, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(resp.finish_reason, FinishReason::ToolCalls);
    assert_eq!(resp.message.reasoning.as_deref(), Some("Let me check."));
    let tcs = resp.message.tool_calls.as_ref().unwrap();
    // OAuth mcp__read_file unprefixed back to offered tool name read_file
    assert_eq!(tcs[0].function.name, "read_file");
    assert_eq!(tcs[0].function.arguments, r#"{"path":"Cargo.toml"}"#);

    // Verify signed thinking + redacted_thinking replay cleanly into next turn's Anthropic payload
    let (_sys, replayed) = convert_messages_to_anthropic(&[resp.message], false);
    let content = replayed[0]["content"].as_array().unwrap();
    assert_eq!(content[0]["type"], "thinking");
    assert_eq!(content[0]["signature"], "sig_abc123");
    assert_eq!(content[1]["type"], "redacted_thinking");
    assert_eq!(content[1]["data"], "opaque_blob");
    // Verify Anthropic thinking rules: temperature omitted & max_tokens clamped > budget_tokens
    let thinking_server = MockServer::start().await;
    let mut thinking_req = CompletionRequest::new("claude-opus-4-6", vec![Message::user("think")]);
    thinking_req.temperature = Some(0.7);
    thinking_req.max_tokens = Some(1024);
    thinking_req.reasoning_effort = Some(hermes_types::wire::ReasoningEffort::High);
    thinking_req.stream = false;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(wiremock::matchers::body_partial_json(json!({
            "max_tokens": 20480,
            "thinking": { "type": "enabled", "budget_tokens": 16384 }
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "content": [{ "type": "text", "text": "thought done" }],
            "stop_reason": "end_turn"
        })))
        .mount(&thinking_server)
        .await;
    let thinking_transport = AnthropicTransport::new(AnthropicConfig::new(
        thinking_server.uri(),
        "sk-ant-api03-test",
    ))
    .unwrap();
    let t_resp = thinking_transport
        .complete(thinking_req, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(t_resp.message.content.unwrap().as_text(), "thought done");
    let received = thinking_server.received_requests().await.unwrap();
    let sent_json: serde_json::Value = serde_json::from_slice(&received[0].body).unwrap();
    assert!(
        sent_json.get("temperature").is_none(),
        "temperature must be omitted when Anthropic thinking is enabled"
    );
}

#[tokio::test]
async fn test_responses_api_sse_aliasing_and_reasoning_item_replay() {
    let server = MockServer::start().await;

    // Cache scope & bounding parity
    assert_eq!(
        cache_scope_from_session_id("cron_daily_brief_20261225_093000"),
        "cron_daily_brief"
    );
    let long_key = "a".repeat(80);
    let bounded = bounded_prompt_cache_key(&long_key).unwrap();
    assert!(bounded.starts_with("pck_"));
    assert_eq!(bounded.len(), 28);

    let sse_body = concat!(
        "data: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"Planning search.\"}\n\n",
        "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"reasoning\",\"id\":\"rs_1\",\"encrypted_content\":\"enc_xyz\"}}\n\n",
        "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"function_call\",\"id\":\"fc_1\",\"call_id\":\"call_ws1\",\"name\":\"hermes_web_search\"}}\n\n",
        "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"delta\":\"{\\\"q\\\":\\\"hermes-rs\\\"}\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":50,\"output_tokens\":25,\"output_tokens_details\":{\"reasoning_tokens\":12}}}}\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let cfg = ResponsesApiConfig::new(format!("{}/v1", server.uri()), Some("xai-test".to_string()));
    let transport = ResponsesApiTransport::new(cfg).unwrap();

    let mut req = CompletionRequest::new("grok-4", vec![Message::user("search")]);
    req.session_id = Some("cron_daily_20261225_093000".to_string());
    req.tools.push(ToolDefinition {
        name: "web_search".to_string(),
        description: "Search web".to_string(),
        parameters: json!({"type": "object"}),
    });

    let resp = transport
        .complete(req, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(resp.finish_reason, FinishReason::ToolCalls);
    // hermes_web_search unaliased back to web_search!
    let tcs = resp.message.tool_calls.as_ref().unwrap();
    assert_eq!(tcs[0].id, "call_ws1");
    assert_eq!(tcs[0].function.name, "web_search");
    assert_eq!(
        resp.message.codex_reasoning_items.as_ref().unwrap()[0]["encrypted_content"],
        "enc_xyz"
    );
    assert_eq!(resp.usage.unwrap().reasoning_tokens, 12);
}

#[tokio::test]
async fn test_bedrock_converse_stream_sigv4_and_eventstream() {
    let server = MockServer::start().await;

    let mut binary_body = Vec::new();
    binary_body.extend(encode_bedrock_event(
        "contentBlockDelta",
        &json!({
            "contentBlockIndex": 0,
            "delta": { "reasoningContent": { "text": "Bedrock reasoning" } }
        }),
    ));
    binary_body.extend(encode_bedrock_event(
        "contentBlockDelta",
        &json!({
            "contentBlockIndex": 1,
            "delta": { "text": "Hello from Bedrock!" }
        }),
    ));
    binary_body.extend(encode_bedrock_event(
        "contentBlockStart",
        &json!({
            "contentBlockIndex": 2,
            "start": { "toolUse": { "toolUseId": "tu_1", "name": "terminal" } }
        }),
    ));
    binary_body.extend(encode_bedrock_event(
        "contentBlockDelta",
        &json!({
            "contentBlockIndex": 2,
            "delta": { "toolUse": { "input": "{\"command\":\"ls\"}" } }
        }),
    ));
    binary_body.extend(encode_bedrock_event(
        "messageStop",
        &json!({ "stopReason": "tool_use" }),
    ));
    binary_body.extend(encode_bedrock_event(
        "metadata",
        &json!({ "usage": { "inputTokens": 77, "outputTokens": 33 } }),
    ));

    Mock::given(method("POST"))
        .and(path("/model/anthropic.claude-3-5-sonnet/converse-stream"))
        .and(header_exists("authorization"))
        .and(header_exists("x-amz-date"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/vnd.amazon.eventstream")
                .set_body_bytes(binary_body),
        )
        .mount(&server)
        .await;

    let mut cfg = BedrockConfig::new(
        "us-east-1",
        "AKIAIOSFODNN7EXAMPLE",
        "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
    );
    cfg.endpoint_override = Some(server.uri());
    let transport = BedrockTransport::new(cfg).unwrap();

    let req = CompletionRequest::new("anthropic.claude-3-5-sonnet", vec![Message::user("hi")]);
    let resp = transport
        .complete(req, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(resp.finish_reason, FinishReason::ToolCalls);
    assert_eq!(resp.message.reasoning.as_deref(), Some("Bedrock reasoning"));
    assert_eq!(
        resp.message.content.as_ref().unwrap().as_text(),
        "Hello from Bedrock!"
    );
    let tcs = resp.message.tool_calls.as_ref().unwrap();
    assert_eq!(tcs[0].id, "tu_1");
    assert_eq!(tcs[0].function.name, "terminal");
    assert_eq!(tcs[0].function.arguments, r#"{"command":"ls"}"#);
    assert_eq!(resp.usage.unwrap().input_tokens, 77);
    assert_eq!(resp.usage.unwrap().output_tokens, 33);
}

#[test]
fn test_external_process_acp_tool_call_bridge() {
    let tools = vec![ToolDefinition {
        name: "read_file".to_string(),
        description: "Read file".to_string(),
        parameters: json!({"type": "object"}),
    }];
    let sections = render_tool_bridge_sections(&tools);
    assert_eq!(sections.len(), 1);
    assert!(sections[0].contains("<tool_call>"));

    let raw = r#"Checking file now.
<tool_call>{"type":"function","function":{"name":"read_file","arguments":{"path":"src/lib.rs"}}}</tool_call>
Done."#;
    let (calls, cleaned) = extract_tool_calls_from_text(raw);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "acp_call_1");
    assert_eq!(calls[0].function.name, "read_file");
    assert_eq!(calls[0].function.arguments, r#"{"path":"src/lib.rs"}"#);
    assert_eq!(cleaned, "Checking file now.\n\nDone.");
}

#[tokio::test]
async fn test_auxiliary_client_over_wiremock() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "Compressed summary." },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 10, "completion_tokens": 3 }
        })))
        .mount(&server)
        .await;

    let cfg =
        ChatCompletionsConfig::new(format!("{}/v1", server.uri()), Some("sk-test".to_string()));
    let transport: Arc<dyn ProviderTransport> =
        Arc::new(ChatCompletionsTransport::new(cfg).unwrap());
    let aux = AuxiliaryClient::new(transport, "google/gemini-3-flash-preview");

    let msg = aux
        .call_llm(AuxiliaryLlmRequest {
            task: "compression".to_string(),
            messages: vec![Message::user("Summarize this")],
            model_override: None,
            temperature: Some(0.2),
            max_tokens: Some(256),
        })
        .await
        .unwrap();

    assert_eq!(msg.content.unwrap().as_text(), "Compressed summary.");

    // Ensure CredentialPool mark_failed + mark_success work cleanly
    let pool = CredentialPool::from_single("only-key");
    pool.mark_failed("only-key", Duration::from_secs(10));
    assert_eq!(pool.acquire().unwrap().as_str(), "only-key");
    pool.mark_success("only-key");
}
