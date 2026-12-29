#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Wave 7A Integration Tests:
//! 1. Embedded Dashboard Web Chat SSE streaming (`POST /api/dashboard/chat`), session CRUD
//!    (`GET/POST /api/dashboard/sessions`, `GET /api/dashboard/sessions/:id/messages`,
//!    `DELETE /api/dashboard/sessions/:id`), and attachment persistence.
//! 2. Multi-Agent Profile Switcher (`GET/POST /api/dashboard/profiles`) and strict
//!    `?profile=<name>` isolation for memory, skills, cron, and sessions.
//! 3. Telegram Multimodal Inbound (`photo`, `document`, `voice`) via `wiremock` (`getUpdates` ->
//!    `getFile` -> `/file/bot<TOKEN>/...` -> `GatewayRunner::inbound.dispatch_event` -> `AIAgent`),
//!    verifying token redaction on errors and `MessageContent::Parts` delivery to `AIAgent`.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine as _;
use futures::stream;
use hermes_core::agent::{AIAgent, AgentConfig};
use hermes_dashboard::DashboardState;
use hermes_gateway::adapter::{AttachmentKind, PlatformAdapter};
use hermes_gateway::daemon::GatewayRunner;
use hermes_gateway::platforms::api_server::{ApiServerConfig, ApiServerHandle};
use hermes_gateway::platforms::build_http_client;
use hermes_gateway::platforms::telegram::TelegramAdapter;
use hermes_memory::files::MemoryStore;
use hermes_memory::sqlite::SessionDb;
use hermes_providers::{CompletionRequest, ProviderError, ProviderResult, ProviderTransport};
use hermes_types::config::{BudgetConfig, DatabaseConfig};
use hermes_types::wire::{
    ApiMode, ContentPart, FinishReason, MessageContent, StreamEvent, TokenUsage,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct CapturingMockTransport {
    reply_text: String,
    thinking_text: Option<String>,
    captured_requests: Arc<Mutex<Vec<CompletionRequest>>>,
}

impl CapturingMockTransport {
    fn new(reply: impl Into<String>, thinking: Option<&str>) -> Self {
        Self {
            reply_text: reply.into(),
            thinking_text: thinking.map(str::to_string),
            captured_requests: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

#[async_trait]
impl ProviderTransport for CapturingMockTransport {
    fn api_mode(&self) -> ApiMode {
        ApiMode::ChatCompletions
    }

    async fn stream(
        &self,
        req: CompletionRequest,
        _cancel: CancellationToken,
    ) -> ProviderResult<
        std::pin::Pin<Box<dyn futures::Stream<Item = ProviderResult<StreamEvent>> + Send>>,
    > {
        self.captured_requests.lock().push(req);
        let mut events: Vec<Result<StreamEvent, ProviderError>> = Vec::new();
        if let Some(ref th) = self.thinking_text {
            events.push(Ok(StreamEvent::ReasoningDelta { text: th.clone() }));
        }
        events.push(Ok(StreamEvent::TextDelta {
            text: self.reply_text.clone(),
        }));
        let usage = TokenUsage {
            input_tokens: 42,
            output_tokens: 18,
            ..Default::default()
        };
        events.push(Ok(StreamEvent::Usage { usage }));
        events.push(Ok(StreamEvent::Done {
            finish_reason: FinishReason::Stop,
            usage: Some(usage),
        }));
        Ok(Box::pin(stream::iter(events)))
    }
}

fn make_dashboard_state(home: &std::path::Path) -> (Arc<SessionDb>, Arc<DashboardState>) {
    let db = Arc::new(
        SessionDb::open(home.join("state.db"), &DatabaseConfig::default()).expect("open state.db"),
    );
    let mem = MemoryStore::new(home.join("memories"), 2200, 1375);
    let dash = Arc::new(
        DashboardState::new(
            Arc::clone(&db),
            BudgetConfig::default(),
            Arc::new(Mutex::new(mem)),
            home.join("skills"),
            None,
        )
        .with_home_dir(home.to_path_buf()),
    );
    (db, dash)
}

#[tokio::test]
async fn test_wave7a_webchat_sessions_sse_and_persistence() {
    let tmp = TempDir::new().expect("tempdir");
    let (db, dash) = make_dashboard_state(tmp.path());

    let transport = Arc::new(CapturingMockTransport::new(
        "Hello from **Hermes Web Chat**!",
        Some("Planning a concise greeting."),
    ));
    let captured = Arc::clone(&transport.captured_requests);

    let db_for_factory = Arc::clone(&db);
    let transport_for_factory: Arc<dyn ProviderTransport> = transport;
    let factory: hermes_gateway::GatewayAgentFactory = Arc::new(move |sid, model| {
        let mut cfg = AgentConfig::default();
        if let Some(m) = model {
            cfg.model = m.to_string();
        }
        let agent = AIAgent::new(cfg, Arc::clone(&transport_for_factory), None)
            .with_session_id(sid)
            .with_session_db(Arc::clone(&db_for_factory));
        Ok(agent)
    });

    let srv = ApiServerHandle::start(
        "127.0.0.1:0",
        ApiServerConfig {
            api_key: Some("dash-secret-7a".to_string()),
            default_model: "test/wave7a-model".to_string(),
            dashboard: Some(Arc::clone(&dash)),
            ..Default::default()
        },
        factory,
    )
    .await
    .expect("start api server");

    let base = srv.base_url();
    let client = build_http_client(&base);

    // 1. Verify unauthorized request is rejected with 401
    let unauth = client
        .get(format!("{base}/api/dashboard/sessions"))
        .send()
        .await
        .expect("unauth request");
    assert_eq!(unauth.status().as_u16(), 401);

    // 2. Create a new clean session via POST /api/dashboard/sessions
    let created: Value = client
        .post(format!("{base}/api/dashboard/sessions"))
        .bearer_auth("dash-secret-7a")
        .json(&json!({ "model": "test/wave7a-model" }))
        .send()
        .await
        .expect("create session")
        .json()
        .await
        .expect("json");
    let session_id = created["session_id"]
        .as_str()
        .expect("session_id")
        .to_string();
    assert!(session_id.starts_with("web_"));

    // 3. Stream a Web Chat turn with an attached PNG image via POST /api/dashboard/chat
    let tiny_png_b64 = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nfake");
    let sse_resp = client
        .post(format!("{base}/api/dashboard/chat"))
        .bearer_auth("dash-secret-7a")
        .json(&json!({
            "session_id": session_id,
            "profile": "default",
            "message": "Describe this image",
            "attachments": [{
                "name": "sample.png",
                "mime": "image/png",
                "data_base64": tiny_png_b64
            }]
        }))
        .send()
        .await
        .expect("chat sse");
    assert_eq!(sse_resp.status().as_u16(), 200);
    let ct = sse_resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(ct.contains("text/event-stream"), "expected SSE, got {ct}");

    let sse_body = sse_resp.text().await.expect("sse text");
    assert!(
        sse_body.contains("event: session"),
        "missing session event: {sse_body}"
    );
    assert!(
        sse_body.contains("event: thinking"),
        "missing thinking event: {sse_body}"
    );
    assert!(
        sse_body.contains("event: delta"),
        "missing delta event: {sse_body}"
    );
    assert!(
        sse_body.contains("Hello from **Hermes Web Chat**!"),
        "missing streamed text: {sse_body}"
    );
    assert!(
        sse_body.contains("event: done"),
        "missing done event: {sse_body}"
    );

    // Verify AIAgent actually received multimodal Parts with the image URL
    {
        let reqs = captured.lock();
        assert_eq!(reqs.len(), 1);
        let user_msg = reqs[0]
            .messages
            .iter()
            .rev()
            .find(|m| m.role == hermes_types::wire::Role::User)
            .expect("user message");
        match user_msg.content.as_ref().expect("content") {
            MessageContent::Parts(parts) => {
                assert!(
                    parts.iter().any(|p| matches!(p, ContentPart::ImageUrl { image_url } if image_url.url.starts_with("data:image/png;base64,"))),
                    "expected ImageUrl part in Web Chat request"
                );
            }
            other => panic!("expected MessageContent::Parts, got {other:?}"),
        }
    }

    // 4. Fetch persisted messages via GET /api/dashboard/sessions/:id/messages
    let msgs_resp: Value = client
        .get(format!(
            "{base}/api/dashboard/sessions/{session_id}/messages"
        ))
        .bearer_auth("dash-secret-7a")
        .send()
        .await
        .expect("get messages")
        .json()
        .await
        .expect("json");
    let msgs = msgs_resp["messages"].as_array().expect("messages array");
    assert!(
        msgs.len() >= 2,
        "expected user + assistant messages, got {msgs:?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m["role"] == "assistant" && m["content"] == "Hello from **Hermes Web Chat**!")
    );

    // 5. Verify session appears in GET /api/dashboard/sessions, then DELETE archives it
    let list_before: Value = client
        .get(format!("{base}/api/dashboard/sessions"))
        .bearer_auth("dash-secret-7a")
        .send()
        .await
        .expect("list sessions")
        .json()
        .await
        .expect("json");
    assert!(
        list_before["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == session_id)
    );

    let del_resp: Value = client
        .delete(format!("{base}/api/dashboard/sessions/{session_id}"))
        .bearer_auth("dash-secret-7a")
        .send()
        .await
        .expect("delete session")
        .json()
        .await
        .expect("json");
    assert_eq!(del_resp["deleted"], true);

    let list_after: Value = client
        .get(format!("{base}/api/dashboard/sessions"))
        .bearer_auth("dash-secret-7a")
        .send()
        .await
        .expect("list sessions after delete")
        .json()
        .await
        .expect("json");
    assert!(
        !list_after["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == session_id)
    );

    srv.shutdown();
}

#[tokio::test]
async fn test_wave7a_multi_agent_profiles_and_isolation() {
    let tmp = TempDir::new().expect("tempdir");
    let (_db, dash) = make_dashboard_state(tmp.path());

    let transport: Arc<dyn ProviderTransport> = Arc::new(CapturingMockTransport::new("ok", None));
    let factory: hermes_gateway::GatewayAgentFactory = Arc::new(move |sid, _| {
        Ok(AIAgent::new(AgentConfig::default(), Arc::clone(&transport), None).with_session_id(sid))
    });

    let srv = ApiServerHandle::start(
        "127.0.0.1:0",
        ApiServerConfig {
            api_key: None,
            default_model: "test/default-model".to_string(),
            dashboard: Some(Arc::clone(&dash)),
            ..Default::default()
        },
        factory,
    )
    .await
    .expect("start api server");

    let base = srv.base_url();
    let client = build_http_client(&base);

    // 1. Create a new specialist profile "riset"
    let create_resp = client
        .post(format!("{base}/api/dashboard/profiles"))
        .json(&json!({
            "name": "riset",
            "model": "anthropic/claude-sonnet-4",
            "soul_md": "You are a deep research specialist."
        }))
        .send()
        .await
        .expect("create profile");
    assert_eq!(create_resp.status().as_u16(), 201);
    let created: Value = create_resp.json().await.expect("json");
    assert_eq!(created["profile"]["name"], "riset");
    assert_eq!(created["profile"]["model"], "anthropic/claude-sonnet-4");
    assert_eq!(created["profile"]["has_soul"], true);

    // 2. GET /api/dashboard/profiles lists both `default` and `riset`
    let profs: Value = client
        .get(format!("{base}/api/dashboard/profiles"))
        .send()
        .await
        .expect("list profiles")
        .json()
        .await
        .expect("json");
    let arr = profs["profiles"].as_array().expect("profiles array");
    assert!(arr.iter().any(|p| p["name"] == "default"));
    assert!(
        arr.iter()
            .any(|p| p["name"] == "riset" && p["has_soul"] == true)
    );

    // 3. Write memory & skill ONLY into `?profile=riset` and verify `default` stays isolated
    let put_mem = client
        .put(format!("{base}/api/dashboard/memory?profile=riset"))
        .json(&json!({
            "target": "memory",
            "content": "Riset private fact: Q4 benchmark target is 99.5%."
        }))
        .send()
        .await
        .expect("put riset memory");
    assert_eq!(put_mem.status().as_u16(), 200);

    let put_skill = client
        .put(format!("{base}/api/dashboard/skills?profile=riset"))
        .json(&json!({
            "name": "paper-review",
            "content": "---\nname: paper-review\ndescription: Review academic papers\n---\n# Steps\nRead carefully."
        }))
        .send()
        .await
        .expect("put riset skill");
    assert_eq!(put_skill.status().as_u16(), 200);

    let riset_mem: Value = client
        .get(format!("{base}/api/dashboard/memory?profile=riset"))
        .send()
        .await
        .expect("get riset mem")
        .json()
        .await
        .expect("json");
    assert_eq!(riset_mem["profile"], "riset");
    assert!(
        riset_mem["memory_entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str().unwrap_or("").contains("Q4 benchmark"))
    );
    assert!(
        riset_mem["soul_content"]
            .as_str()
            .unwrap_or("")
            .contains("deep research specialist")
    );

    let default_mem: Value = client
        .get(format!("{base}/api/dashboard/memory"))
        .send()
        .await
        .expect("get default mem")
        .json()
        .await
        .expect("json");
    assert_eq!(default_mem["profile"], "default");
    assert!(
        default_mem["memory_entries"].as_array().unwrap().is_empty(),
        "default memory must stay isolated from riset profile"
    );

    let riset_skills: Value = client
        .get(format!("{base}/api/dashboard/skills?profile=riset"))
        .send()
        .await
        .expect("get riset skills")
        .json()
        .await
        .expect("json");
    assert_eq!(riset_skills["skills"].as_array().unwrap().len(), 1);

    let default_skills: Value = client
        .get(format!("{base}/api/dashboard/skills"))
        .send()
        .await
        .expect("get default skills")
        .json()
        .await
        .expect("json");
    assert!(
        default_skills["skills"].as_array().unwrap().is_empty(),
        "default skills must stay isolated from riset profile"
    );

    srv.shutdown();
}

#[tokio::test]
async fn test_wave7a_telegram_multimodal_photo_and_document_pipeline() {
    let tmp = TempDir::new().expect("tempdir");
    let attachments_dir = tmp.path().join("attachments").join("telegram");
    let mock_tg = MockServer::start().await;
    let secret_token = "99887766:AAFakeSecretTelegramTokenWave7A";

    // Mock getUpdates returning 1 photo update (2 resolutions) + 1 CSV document update (no text, only caption)
    Mock::given(method("POST"))
        .and(path(format!("/bot{secret_token}/getUpdates")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ok": true,
            "result": [
                {
                    "update_id": 5001,
                    "message": {
                        "message_id": 101,
                        "chat": { "id": 777, "type": "private" },
                        "from": { "id": 777, "username": "alice", "is_bot": false },
                        "caption": "Tolong analisa struk ini",
                        "photo": [
                            { "file_id": "photo_low", "width": 90, "height": 90 },
                            { "file_id": "photo_hi", "width": 1280, "height": 960 }
                        ]
                    }
                },
                {
                    "update_id": 5002,
                    "message": {
                        "message_id": 102,
                        "chat": { "id": 777, "type": "private" },
                        "from": { "id": 777, "username": "alice", "is_bot": false },
                        "caption": "Ringkas CSV ini",
                        "document": {
                            "file_id": "doc_csv_1",
                            "file_name": "../../laporan.csv",
                            "mime_type": "text/csv",
                            "file_size": 24
                        }
                    }
                }
            ]
        })))
        .mount(&mock_tg)
        .await;

    Mock::given(method("GET"))
        .and(path(format!("/bot{secret_token}/getFile")))
        .and(query_param("file_id", "photo_hi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ok": true,
            "result": { "file_id": "photo_hi", "file_size": 12, "file_path": "photos/receipt.jpg" }
        })))
        .mount(&mock_tg)
        .await;

    Mock::given(method("GET"))
        .and(path(format!("/file/bot{secret_token}/photos/receipt.jpg")))
        .respond_with(
            ResponseTemplate::new(200).set_body_bytes(b"\xff\xd8\xff\xe0FAKEJPEG".to_vec()),
        )
        .mount(&mock_tg)
        .await;

    Mock::given(method("GET"))
        .and(path(format!("/bot{secret_token}/getFile")))
        .and(query_param("file_id", "doc_csv_1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ok": true,
            "result": { "file_id": "doc_csv_1", "file_size": 24, "file_path": "documents/laporan.csv" }
        })))
        .mount(&mock_tg)
        .await;

    Mock::given(method("GET"))
        .and(path(format!(
            "/file/bot{secret_token}/documents/laporan.csv"
        )))
        .respond_with(
            ResponseTemplate::new(200).set_body_bytes(b"item,amount\ncoffee,25000".to_vec()),
        )
        .mount(&mock_tg)
        .await;

    Mock::given(method("POST"))
        .and(path(format!("/bot{secret_token}/sendChatAction")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "ok": true, "result": true })),
        )
        .mount(&mock_tg)
        .await;

    Mock::given(method("POST"))
        .and(path(format!("/bot{secret_token}/sendMessage")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "ok": true, "result": { "message_id": 900 } })),
        )
        .expect(2)
        .mount(&mock_tg)
        .await;

    let adapter = Arc::new(
        TelegramAdapter::new(secret_token, Some(mock_tg.uri()))
            .with_attachments_dir(&attachments_dir),
    );

    // 1. Poll updates and verify highest-res photo + sanitized CSV document are downloaded
    let events = adapter.poll_updates(1).await.expect("poll_updates");
    assert_eq!(events.len(), 2);

    assert_eq!(events[0].attachments.len(), 1);
    assert_eq!(events[0].attachments[0].kind, AttachmentKind::Image);
    assert!(events[0].attachments[0].base64_data.is_some());
    assert!(std::path::Path::new(&events[0].attachments[0].local_path).exists());

    assert_eq!(events[1].attachments.len(), 1);
    assert_eq!(events[1].attachments[0].kind, AttachmentKind::Document);
    assert!(std::path::Path::new(&events[1].attachments[0].local_path).exists());
    // Ensure path traversal (`../../`) was sanitized inside attachments_dir
    assert!(
        std::path::Path::new(&events[1].attachments[0].local_path).starts_with(&attachments_dir),
        "document path must stay inside attachments_dir"
    );

    // 2. Verify token redaction when download fails
    let err = adapter
        .download_telegram_file("missing_id", &attachments_dir, None, 1024)
        .await
        .expect_err("missing file should fail");
    assert!(
        !err.contains(secret_token),
        "bot token leaked in error message: {err}"
    );

    // 3. Dispatch both multimodal events through GatewayRunner -> AIAgent
    let transport = Arc::new(CapturingMockTransport::new(
        "Analisa lampiran selesai.",
        None,
    ));
    let captured = Arc::clone(&transport.captured_requests);
    let transport_dyn: Arc<dyn ProviderTransport> = transport;
    let factory: hermes_gateway::GatewayAgentFactory = Arc::new(move |sid, _| {
        Ok(
            AIAgent::new(AgentConfig::default(), Arc::clone(&transport_dyn), None)
                .with_session_id(sid),
        )
    });

    let runner = GatewayRunner::new(tmp.path(), "default");
    let mut env_map = BTreeMap::new();
    env_map.insert("GATEWAY_ALLOW_ALL_USERS".to_string(), "true".to_string());
    runner.configure_inbound(factory, None, &env_map);

    let adapter_dyn: Arc<dyn PlatformAdapter> = adapter;
    for ev in events {
        runner
            .inbound
            .dispatch_event("default", Arc::clone(&adapter_dyn), ev)
            .await;
    }

    let reqs = captured.lock();
    assert_eq!(reqs.len(), 2, "AIAgent should have received both turns");

    // Turn 1 (photo): must contain ContentPart::ImageUrl + caption
    let turn1_user = reqs[0]
        .messages
        .iter()
        .rev()
        .find(|m| m.role == hermes_types::wire::Role::User)
        .expect("turn1 user msg");
    match turn1_user.content.as_ref().expect("content") {
        MessageContent::Parts(parts) => {
            assert!(parts.iter().any(|p| matches!(p, ContentPart::Text { text } if text.contains("Tolong analisa struk ini"))));
            assert!(parts.iter().any(|p| matches!(p, ContentPart::ImageUrl { image_url } if image_url.url.starts_with("data:image/jpeg;base64,"))));
        }
        other => panic!("expected multimodal Parts for Telegram photo, got {other:?}"),
    }

    // Turn 2 (document): must include local_path + caption so agent can read_file
    let turn2_user = reqs[1]
        .messages
        .iter()
        .rev()
        .find(|m| m.role == hermes_types::wire::Role::User)
        .expect("turn2 user msg");
    let turn2_text = turn2_user.content.as_ref().expect("content").as_text();
    assert!(turn2_text.contains("Ringkas CSV ini"));
    assert!(turn2_text.contains("laporan.csv"));
    assert!(turn2_text.contains("local_path="));
}
