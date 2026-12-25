#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use futures::{SinkExt, StreamExt, stream};
use hermes_core::agent::{AIAgent, AgentConfig};
use hermes_gateway::GatewayAgentFactory;
use hermes_gateway::adapter::PlatformAdapter;
use hermes_gateway::chunking::{char_len, chunk_markdown_message, utf16_len};
use hermes_gateway::daemon::{GatewayRunner, TokenLock};
use hermes_gateway::delivery::{
    DeliveryLedger, DeliveryRecord, DeliveryTarget, is_silence_narration,
};
use hermes_gateway::ipc::ControlIpcClient;
use hermes_gateway::pairing::{
    ALPHABET, ApproveOutcome, CODE_LENGTH, CODE_TTL_SECONDS, LOCKOUT_SECONDS, MAX_FAILED_ATTEMPTS,
    PairingStore, RequestCodeOutcome,
};
use hermes_gateway::platforms::api_server::{ApiServerConfig, ApiServerHandle};
use hermes_gateway::platforms::msgraph::{MsGraphConfig, MsGraphServerHandle};
use hermes_gateway::platforms::relay::RelayAdapter;
use hermes_gateway::platforms::webhook::{
    WebhookRouteConfig, WebhookServerHandle, WebhookSignatureScheme, hmac_sha256,
    verify_webhook_signature,
};
use hermes_gateway::session::{
    AllowlistPolicy, Platform, SessionSource, build_session_key, parse_session_key,
    session_key_namespace,
};
use hermes_gateway::session_rules_gw::{
    AUDIO_OMITTED_TEXT, RETAINED_PREFIX, can_fold_user_sources, compacted_api_payload,
    data_url_bytes, merged_text_constituents, normalize_task_payload,
    reconcile_merged_display_identity, row_provenance_tag, validate_attachment_manifest_entry,
};
use hermes_providers::{CompletionRequest, ProviderResult, ProviderTransport, TransportStream};
use hermes_types::wire::{ApiMode, FinishReason, Role, StreamEvent};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

struct MockGatewayProvider;

#[async_trait]
impl ProviderTransport for MockGatewayProvider {
    fn api_mode(&self) -> ApiMode {
        ApiMode::ChatCompletions
    }

    async fn stream(
        &self,
        request: CompletionRequest,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> ProviderResult<TransportStream> {
        let last_user = request
            .messages
            .iter()
            .rev()
            .find(|m| matches!(m.role, Role::User))
            .and_then(|m| m.content.as_ref())
            .map(|c| c.as_text())
            .unwrap_or_default();
        let reply = format!("Gateway AIAgent reply: {last_user}");
        let events: Vec<ProviderResult<StreamEvent>> = vec![
            Ok(StreamEvent::TextDelta { text: reply }),
            Ok(StreamEvent::Done {
                finish_reason: FinishReason::Stop,
                usage: None,
            }),
        ];
        Ok(Box::pin(stream::iter(events)))
    }
}

fn mock_gw_factory() -> GatewayAgentFactory {
    Arc::new(|session_id: &str, model_override: Option<&str>| {
        let mut cfg = AgentConfig::default();
        if let Some(m) = model_override {
            cfg.model = m.to_string();
        }
        cfg.platform = "api_server".to_string();
        Ok(AIAgent::new(
            cfg,
            Arc::new(MockGatewayProvider) as Arc<dyn ProviderTransport>,
            None,
        )
        .with_session_id(session_id))
    })
}

fn loopback_http_client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

#[test]
fn test_session_key_roundtrip_namespaces_and_allowlists() {
    assert_eq!(session_key_namespace(None), "agent:main");
    assert_eq!(session_key_namespace(Some("default")), "agent:main");
    assert_eq!(session_key_namespace(Some("main")), "agent:main~");
    assert_eq!(session_key_namespace(Some("work")), "agent:work");

    // Slack group with scope_id + user isolation
    let mut src = SessionSource::new(Platform::Slack, "C12345");
    src.chat_type = "group".to_string();
    src.scope_id = Some("T99999".to_string());
    src.user_id = Some("U42".to_string());
    let key = build_session_key(&src, true, false, Some("work"));
    assert_eq!(key, "agent:work:slack:group:T99999:C12345:U42");

    let parsed = parse_session_key(&key).unwrap();
    assert_eq!(parsed.profile.as_deref(), Some("work"));
    assert_eq!(parsed.platform, Platform::Slack);
    assert_eq!(parsed.chat_type, "group");
    assert_eq!(parsed.scope_id.as_deref(), Some("T99999"));
    assert_eq!(parsed.tail_segments, vec!["C12345", "U42"]);

    // Discord prospective auto-thread continuity
    let mut dsrc = SessionSource::new(Platform::Discord, "chan-1");
    dsrc.chat_type = "channel".to_string();
    dsrc.prospective_thread_id = Some("thr-77".to_string());
    let dkey = build_session_key(&dsrc, true, false, None);
    assert_eq!(dkey, "agent:main:discord:thread:chan-1:thr-77");

    // Allowlist + PairingStore union
    let tmp = tempfile::tempdir().unwrap();
    let pairing = PairingStore::new(tmp.path());
    let policy = AllowlistPolicy::from_csv("alice", "chat-vip");
    assert!(policy.is_authorized(Platform::Telegram, Some("alice"), None, Some(&pairing)));
    assert!(policy.is_authorized(
        Platform::Telegram,
        Some("bob"),
        Some("chat-vip"),
        Some(&pairing)
    ));
    assert!(!policy.is_authorized(
        Platform::Telegram,
        Some("bob"),
        Some("chat-other"),
        Some(&pairing)
    ));
}

#[test]
fn test_dm_pairing_alphabet_ttl_rate_limit_and_lockout() {
    let tmp = tempfile::tempdir().unwrap();
    let store = PairingStore::new(tmp.path());

    let t0 = 1_700_000_000u64;
    let code = match store.request_code("telegram", "u1", t0).unwrap() {
        RequestCodeOutcome::Issued(c) => c,
        other => panic!("expected Issued, got {other:?}"),
    };
    assert_eq!(code.len(), CODE_LENGTH);
    assert!(code.chars().all(|c| ALPHABET.contains(c)));

    // Rate limit within 10 minutes
    assert!(matches!(
        store.request_code("telegram", "u1", t0 + 60).unwrap(),
        RequestCodeOutcome::RateLimited { .. }
    ));

    // Max 3 pending per platform
    let code2 = match store.request_code("telegram", "u2", t0 + 1).unwrap() {
        RequestCodeOutcome::Issued(c) => c,
        other => panic!("expected Issued, got {other:?}"),
    };
    let _code3 = match store.request_code("telegram", "u3", t0 + 2).unwrap() {
        RequestCodeOutcome::Issued(c) => c,
        other => panic!("expected Issued, got {other:?}"),
    };
    assert_eq!(
        store.request_code("telegram", "u4", t0 + 3).unwrap(),
        RequestCodeOutcome::PendingCapacityReached
    );

    // Approve code2 succeeds
    assert_eq!(
        store.approve_code("telegram", &code2, t0 + 10).unwrap(),
        ApproveOutcome::Approved {
            user_id: "u2".to_string()
        }
    );
    assert!(store.is_approved("telegram", "u2"));
    assert!(store.revoke("telegram", "u2").unwrap());
    assert!(!store.is_approved("telegram", "u2"));

    // Expired code rejected after 1h TTL
    assert_eq!(
        store
            .approve_code("telegram", &code, t0 + CODE_TTL_SECONDS + 1)
            .unwrap(),
        ApproveOutcome::Expired
    );

    // 5 failed approvals trigger 1h lockout
    let t1 = t0 + 10_000;
    for i in 0..MAX_FAILED_ATTEMPTS - 1 {
        assert_eq!(
            store
                .approve_code("discord", "BADCODE1", t1 + u64::from(i))
                .unwrap(),
            ApproveOutcome::InvalidCode
        );
    }
    assert_eq!(
        store.approve_code("discord", "BADCODE1", t1 + 10).unwrap(),
        ApproveOutcome::LockedOut {
            retry_after_secs: LOCKOUT_SECONDS
        }
    );
}

#[test]
fn test_markdown_chunking_fences_inline_code_links_tables_and_utf16() {
    // 1. Fenced code block closes and reopens with same language tag + (1/N) indicator
    let code_msg = format!(
        "Intro line\n```rust\n{}\n```",
        (0..20)
            .map(|i| format!("let val_{i} = \"hello_world_{i}\";"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let chunks = chunk_markdown_message(&code_msg, 140, char_len);
    assert!(chunks.len() >= 2, "expected multiple chunks");
    assert!(chunks[0].contains("```rust"));
    assert!(chunks[0].contains("```\n") || chunks[0].contains("\n``` (1/"));
    assert!(chunks[1].starts_with("```rust\n"));
    assert!(chunks[0].ends_with(&format!("(1/{})", chunks.len())));

    // 2. Inline code & Markdown links are not split mid-span
    let link_msg = "Check `very_important_identifier` and visit [Hermes Docs](https://docs.hermes.local/guide/reference) right now for full details about chunking.";
    let link_chunks = chunk_markdown_message(link_msg, 85, char_len);
    for c in &link_chunks {
        assert_eq!(
            c.matches('`').count() % 2,
            0,
            "chunk has unbalanced backticks: {c}"
        );
    }

    // 3. Pipe table splits between rows and repeats header+separator
    let table_msg = "| ColA | ColB |\n|---|---|\n| row1_aaa | val1_bbb |\n| row2_aaa | val2_bbb |\n| row3_aaa | val3_bbb |\n| row4_aaa | val4_bbb |\n| row5_aaa | val5_bbb |";
    let table_chunks = chunk_markdown_message(table_msg, 110, char_len);
    assert!(table_chunks.len() >= 2);
    assert!(table_chunks[1].contains("| ColA | ColB |\n|---|---|"));

    // 4. Telegram UTF-16 code-unit length (each emoji is 2 UTF-16 units)
    let emoji = "🚀".repeat(30); // 30 chars, 60 UTF-16 units
    assert_eq!(char_len(&emoji), 30);
    assert_eq!(utf16_len(&emoji), 60);
    let tg_chunks = chunk_markdown_message(&emoji, 40, utf16_len);
    assert!(tg_chunks.len() >= 2, "must split by UTF-16 length");
}

#[tokio::test]
async fn test_webhook_hmac_all_schemes_replay_dedup_coalesce_and_msgraph() {
    let secret = "super-webhook-secret";
    let body = br#"{"repo":{"name":"hermes-rs"},"action":"opened"}"#;
    let now = chrono::Utc::now().timestamp();

    // Verify all 5 HMAC schemes directly
    let gh_sig = format!(
        "sha256={}",
        hex::encode(hmac_sha256(secret.as_bytes(), body))
    );
    let mut gh_h = BTreeMap::new();
    gh_h.insert("x-hub-signature-256".to_string(), gh_sig.clone());
    assert_eq!(
        verify_webhook_signature(
            &gh_h,
            body,
            secret,
            Some(WebhookSignatureScheme::GitHub),
            now
        )
        .unwrap()
        .scheme,
        WebhookSignatureScheme::GitHub
    );

    let mut gl_h = BTreeMap::new();
    gl_h.insert("x-gitlab-token".to_string(), secret.to_string());
    assert_eq!(
        verify_webhook_signature(
            &gl_h,
            body,
            secret,
            Some(WebhookSignatureScheme::GitLab),
            now
        )
        .unwrap()
        .scheme,
        WebhookSignatureScheme::GitLab
    );

    let mut lin_h = BTreeMap::new();
    lin_h.insert(
        "linear-signature".to_string(),
        hex::encode(hmac_sha256(secret.as_bytes(), body)),
    );
    assert_eq!(
        verify_webhook_signature(
            &lin_h,
            body,
            secret,
            Some(WebhookSignatureScheme::Linear),
            now
        )
        .unwrap()
        .scheme,
        WebhookSignatureScheme::Linear
    );

    let svix_id = "msg_svix_1";
    let mut svix_signed = format!("{svix_id}.{now}.").into_bytes();
    svix_signed.extend_from_slice(body);
    let svix_sig = format!(
        "v1,{}",
        BASE64_STD.encode(hmac_sha256(secret.as_bytes(), &svix_signed))
    );
    let mut svix_h = BTreeMap::new();
    svix_h.insert("svix-id".to_string(), svix_id.to_string());
    svix_h.insert("svix-timestamp".to_string(), now.to_string());
    svix_h.insert("svix-signature".to_string(), svix_sig);
    assert_eq!(
        verify_webhook_signature(
            &svix_h,
            body,
            secret,
            Some(WebhookSignatureScheme::Svix),
            now
        )
        .unwrap()
        .delivery_id,
        svix_id
    );

    // Reject stale Generic V2 timestamp
    let mut v2_h = BTreeMap::new();
    let old_ts = now - 900;
    let mut v2_signed = format!("{old_ts}.").into_bytes();
    v2_signed.extend_from_slice(body);
    v2_h.insert("x-webhook-timestamp".to_string(), old_ts.to_string());
    v2_h.insert(
        "x-webhook-signature".to_string(),
        format!(
            "sha256={}",
            hex::encode(hmac_sha256(secret.as_bytes(), &v2_signed))
        ),
    );
    assert!(
        verify_webhook_signature(
            &v2_h,
            body,
            secret,
            Some(WebhookSignatureScheme::GenericV2),
            now
        )
        .is_err()
    );

    // Live Webhook HTTP server: template render + replay dedup + coalescing
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_cb = Arc::clone(&hits);
    let wh = WebhookServerHandle::start(
        "127.0.0.1:0",
        vec![WebhookRouteConfig {
            path: "/hooks/gh".to_string(),
            secret: secret.to_string(),
            scheme: Some(WebhookSignatureScheme::GitHub),
            prompt_template: "PR {action} on {repo.name}".to_string(),
            coalesce_window_ms: 500,
        }],
        Arc::new(move |_route, _prompt, _payload| {
            hits_cb.fetch_add(1, Ordering::SeqCst);
        }),
    )
    .await
    .unwrap();

    let client = loopback_http_client();
    let r1 = client
        .post(format!("{}/hooks/gh", wh.base_url()))
        .header("X-Hub-Signature-256", &gh_sig)
        .body(body.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), 202);
    let r1_json: Value = r1.json().await.unwrap();
    assert_eq!(r1_json["rendered"], "PR opened on hermes-rs");

    // Exact replay is deduplicated (200 duplicate, callback not invoked a second time)
    let r2 = client
        .post(format!("{}/hooks/gh", wh.base_url()))
        .header("X-Hub-Signature-256", &gh_sig)
        .body(body.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), 200);
    assert_eq!(r2.json::<Value>().await.unwrap()["status"], "duplicate");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        wh.coalescer.flush("/hooks/gh").as_deref(),
        Some("PR opened on hermes-rs")
    );
    wh.shutdown();

    // Live MS Graph webhook server: validationToken handshake + clientState + resource filter
    let mg_hits = Arc::new(AtomicUsize::new(0));
    let mg_cb = Arc::clone(&mg_hits);
    let mg = MsGraphServerHandle::start(
        "127.0.0.1:0",
        MsGraphConfig {
            webhook_path: "/msgraph/webhook".to_string(),
            client_state: Some("cs-secret".to_string()),
            accepted_resources: vec!["users/me/messages".to_string()],
        },
        Arc::new(move |_| {
            mg_cb.fetch_add(1, Ordering::SeqCst);
        }),
    )
    .await
    .unwrap();

    let val_resp = client
        .post(format!(
            "{}/msgraph/webhook?validationToken=hello-token-123",
            mg.base_url()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(val_resp.status(), 200);
    assert_eq!(val_resp.text().await.unwrap(), "hello-token-123");

    let notif_resp = client
        .post(format!("{}/msgraph/webhook", mg.base_url()))
        .json(&json!({
            "value": [
                { "subscriptionId": "s1", "changeType": "created", "clientState": "cs-secret", "resource": "users/me/messages/42" },
                { "subscriptionId": "s2", "changeType": "created", "clientState": "wrong", "resource": "users/me/messages/43" }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(notif_resp.status(), 202);
    assert_eq!(notif_resp.json::<Value>().await.unwrap()["accepted"], 1);
    assert_eq!(mg_hits.load(Ordering::SeqCst), 1);
    mg.shutdown();
}

#[tokio::test]
async fn test_native_ipc_control_socket_daemon_token_lock_delivery_and_relay() {
    let tmp = tempfile::tempdir().unwrap();
    let mut runner = GatewayRunner::new(tmp.path(), "default");
    runner.add_multiplex_profile("work");
    assert!(runner.serves_profile("work"));

    // Token lock exclusivity
    runner
        .acquire_token_lock(Platform::Telegram, "bot-token-xyz")
        .unwrap();
    assert!(
        TokenLock::acquire(
            &tmp.path().join("locks"),
            Platform::Telegram,
            "bot-token-xyz"
        )
        .is_err(),
        "second lock on same bot token must fail"
    );

    // Two-stage message guard
    assert!(runner.guard.admit_message("msg-1"));
    assert!(!runner.guard.admit_message("msg-1"));

    // Start native IPC control server (Windows Named Pipe on Windows, Unix socket on Unix)
    let endpoint = runner.start().await.unwrap();
    assert!(!endpoint.is_empty());

    let id_resp = ControlIpcClient::request(tmp.path(), &json!({ "verb": "identify" }))
        .await
        .unwrap();
    assert_eq!(id_resp["ok"], true);
    assert_eq!(id_resp["protocol_version"], 1);

    let prof_resp = ControlIpcClient::request(
        tmp.path(),
        &json!({ "verb": "resolve-profile", "profile": "work" }),
    )
    .await
    .unwrap();
    assert_eq!(prof_resp["served"], true);

    let ticket_resp = ControlIpcClient::request(tmp.path(), &json!({ "verb": "session-ticket" }))
        .await
        .unwrap();
    assert!(ticket_resp["ticket"].as_str().unwrap().starts_with("tkt_"));

    runner.shutdown().await;

    // Delivery ledger & silence narration
    assert!(is_silence_narration("(silent)"));
    assert!(is_silence_narration("🔇"));
    assert!(!is_silence_narration("The system is not silent."));
    assert_eq!(
        DeliveryTarget::parse("telegram:12345"),
        Some(DeliveryTarget::Explicit {
            platform: Platform::Telegram,
            chat_id: "12345".to_string()
        })
    );
    let ledger = DeliveryLedger::load(tmp.path().join("deliveries.json"));
    ledger
        .record(DeliveryRecord {
            delivery_id: "d1".to_string(),
            platform: Platform::Telegram,
            chat_id: "12345".to_string(),
            success: true,
            message_id: Some("m1".to_string()),
            error: None,
            timestamp: chrono::Utc::now(),
        })
        .unwrap();
    assert_eq!(ledger.list().len(), 1);

    // WebSocket RelayAdapter round-trip
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_addr = ws_listener.local_addr().unwrap();
    let ws_task = tokio::spawn(async move {
        let (stream, _) = ws_listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        ws.send(WsMessage::Text(
            json!({
                "type": "capability_descriptor",
                "descriptor": {
                    "fronted_platforms": ["discord"],
                    "max_message_length": 2000,
                    "length_unit": "chars"
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        if let Some(Ok(WsMessage::Text(req))) = ws.next().await {
            let v: Value = serde_json::from_str(&req).unwrap();
            assert_eq!(v["platform"], "discord");
            ws.send(WsMessage::Text(
                json!({ "success": true, "message_id": "relay-msg-99" })
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        }
    });

    let relay = RelayAdapter::new(format!("ws://{ws_addr}"), Some("relay-tok".to_string()));
    relay.connect().await.unwrap();
    assert!(relay.fronts_platform(Platform::Discord));
    assert_eq!(relay.max_message_length(), 2000);
    let send_res = relay
        .send_for_platform(Platform::Discord, "ch-1", "hello relay", None)
        .await
        .unwrap();
    assert!(send_res.success);
    assert_eq!(send_res.message_id.as_deref(), Some("relay-msg-99"));
    relay.disconnect().await.unwrap();
    ws_task.abort();
}

#[tokio::test]
async fn test_api_server_e2e_chat_completions_sse_responses_runs_and_sessions() {
    let mut cfg = ApiServerConfig {
        api_key: Some("sk-gw-secret".to_string()),
        ..Default::default()
    };
    cfg.served_profiles.insert("work".to_string());

    let srv = ApiServerHandle::start("127.0.0.1:0", cfg, mock_gw_factory())
        .await
        .unwrap();
    let client = loopback_http_client();

    // 1. Health & Auth guard
    let health = client
        .get(format!("{}/health", srv.base_url()))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), 200);

    let unauth = client
        .get(format!("{}/v1/models", srv.base_url()))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), 401);

    let models = client
        .get(format!("{}/v1/models", srv.base_url()))
        .bearer_auth("sk-gw-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(models.status(), 200);

    // Unserved profile fails closed with 404
    let bad_prof = client
        .get(format!("{}/p/unknown/v1/models", srv.base_url()))
        .bearer_auth("sk-gw-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_prof.status(), 404);

    // 2. Non-streaming `/v1/chat/completions` executing real `AIAgent::run_conversation`
    let cc = client
        .post(format!("{}/v1/chat/completions", srv.base_url()))
        .bearer_auth("sk-gw-secret")
        .header("X-Hermes-Session-Id", "api-sess-1")
        .json(&json!({
            "model": "hermes-agent",
            "messages": [{ "role": "user", "content": "ping api" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cc.status(), 200);
    assert_eq!(
        cc.headers().get("x-hermes-session-id").unwrap(),
        "api-sess-1"
    );
    let cc_json: Value = cc.json().await.unwrap();
    assert_eq!(
        cc_json["choices"][0]["message"]["content"],
        "Gateway AIAgent reply: ping api"
    );

    // 3. Streaming SSE `/v1/chat/completions`
    let sse_resp = client
        .post(format!("{}/v1/chat/completions", srv.base_url()))
        .bearer_auth("sk-gw-secret")
        .json(&json!({
            "model": "hermes-agent",
            "stream": true,
            "messages": [{ "role": "user", "content": "stream me" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), 200);
    let sse_body = sse_resp.text().await.unwrap();
    assert!(sse_body.contains("Gateway AIAgent reply: stream me"));
    assert!(sse_body.contains("data: [DONE]"));

    // 4. `/v1/responses`
    let resp_api = client
        .post(format!("{}/v1/responses", srv.base_url()))
        .bearer_auth("sk-gw-secret")
        .json(&json!({ "model": "hermes-agent", "input": "responses test" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_api.status(), 200);
    assert_eq!(
        resp_api.json::<Value>().await.unwrap()["output_text"],
        "Gateway AIAgent reply: responses test"
    );

    // 5. `/v1/runs` + `/v1/runs/{id}/events` SSE + steer + stop
    let run_resp = client
        .post(format!("{}/v1/runs", srv.base_url()))
        .bearer_auth("sk-gw-secret")
        .json(&json!({ "prompt": "run agent turn" }))
        .send()
        .await
        .unwrap();
    assert_eq!(run_resp.status(), 200);
    let run_json: Value = run_resp.json().await.unwrap();
    let run_id = run_json["run_id"].as_str().unwrap().to_string();
    assert_eq!(
        run_json["output_text"],
        "Gateway AIAgent reply: run agent turn"
    );

    let evs = client
        .get(format!("{}/v1/runs/{run_id}/events", srv.base_url()))
        .bearer_auth("sk-gw-secret")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(evs.contains("run.completed"));
    assert!(evs.contains("data: [DONE]"));

    let steer = client
        .post(format!("{}/v1/runs/{run_id}/steer", srv.base_url()))
        .bearer_auth("sk-gw-secret")
        .json(&json!({ "message": "adjust direction" }))
        .send()
        .await
        .unwrap();
    assert_eq!(steer.status(), 200);

    // 6. `/api/sessions` list & delete
    let sess_list: Value = client
        .get(format!("{}/api/sessions", srv.base_url()))
        .bearer_auth("sk-gw-secret")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!sess_list["sessions"].as_array().unwrap().is_empty());

    srv.shutdown();
}

#[test]
fn test_fase8a_six_session_rules_modules() {
    // 1. api_payloads.py
    let png_bytes = b"\x89PNG\r\n\x1a\nfake";
    let sha = hex::encode(Sha256::digest(png_bytes));
    let data_url = format!("data:image/png;base64,{}", BASE64_STD.encode(png_bytes));
    let (mime, decoded) = data_url_bytes(&data_url).unwrap();
    assert_eq!(mime, "image/png");
    assert_eq!(decoded, png_bytes);

    let payload = json!({
        "text": [
            { "type": "image_url", "image_url": { "url": data_url } },
            { "type": "input_audio", "input_audio": { "data": "AAAA" } }
        ],
        "api_turn_v1": {
            "media": [{ "sha256": sha }],
            "history": [{ "role": "user", "content": "prev" }]
        }
    });
    let compacted = compacted_api_payload(&payload, "chat:1").unwrap();
    assert_eq!(
        compacted["text"][0]["image_url"]["url"],
        format!("{RETAINED_PREFIX}{sha}")
    );
    assert_eq!(compacted["text"][1]["text"], AUDIO_OMITTED_TEXT);
    assert!(compacted["api_turn_v1"]["history"].is_null());

    // 2. hosted_attachments.py
    let att_id = format!("att_{}", "a".repeat(32));
    let att = validate_attachment_manifest_entry(&json!({
        "attachment_id": att_id,
        "kind": "pdf",
        "name": "spec.pdf",
        "size": 1024,
        "mime": "application/pdf"
    }))
    .unwrap();
    assert_eq!(att.name, "spec.pdf");
    assert!(
        validate_attachment_manifest_entry(&json!({
            "attachment_id": att_id,
            "kind": "pdf",
            "name": "../escape.pdf",
            "size": 1024,
            "mime": "application/pdf"
        }))
        .is_err()
    );

    // 3 & 4. hosted_rooms.py & hosted_tasks.py
    let (_norm, canonical, digest) = normalize_task_payload(&json!({
        "target_profile": "work",
        "prompt": "summarize changes",
        "source_event_seq": 5,
        "input_context": { "watermark": 2, "event_seqs": [3, 4, 5] },
        "lead_routing": true
    }))
    .unwrap();
    assert!(canonical.contains("\"target_profile\":\"work\""));
    assert_eq!(digest.len(), 64);

    // 5. user_provenance.py
    let notice = json!({ "role": "user", "display_kind": "model_switch", "_row_id": 10, "content": "switched" });
    let plain = json!({ "role": "user", "_row_id": 11, "content": "hello" });
    assert_eq!(row_provenance_tag(&notice), "notice");
    assert!(!can_fold_user_sources(&notice, &plain));
    let mut merged = notice.clone();
    reconcile_merged_display_identity(&mut merged, &plain, "_persisted");
    assert!(merged.get("display_kind").is_none());
    assert_eq!(merged["_row_id"], 11);
    assert_eq!(merged["_absorbed_row_ids"], json!([10]));

    let m_row = json!({ "_merged_turn_prefix": "first" });
    assert_eq!(
        merged_text_constituents(&m_row, "first\n\nsecond"),
        Some(vec!["first".to_string(), "second".to_string()])
    );
}
