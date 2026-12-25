#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine;
use futures::{SinkExt, StreamExt};
use hermes_memory::files::MemoryStore;
use hermes_memory::sqlite::SessionDb;
use hermes_sandbox::local::LocalBackend;
use hermes_tools::builtin::connectors::{CatalogItem, ConnectorRecord, ConnectorsStore};
use hermes_tools::builtin::desktop::LocalDesktopUiBridge;
use hermes_tools::builtin::todo::TodoStore;
use hermes_tools::builtin::{CoreToolDeps, ExtendedToolDeps, register_all_builtin_tools};
use hermes_tools::registry::ToolRegistry;
use hermes_types::Result;
use hermes_types::traits::{
    AuxiliaryLlm, AuxiliaryLlmRequest, CronJobRecord, CronStore, ToolContext, ToolDispatcher,
};
use hermes_types::wire::{Message, ToolCall, ToolCallFunction};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn call(id: &str, name: &str, args: Value) -> ToolCall {
    ToolCall {
        id: id.to_string(),
        call_type: "function".to_string(),
        function: ToolCallFunction {
            name: name.to_string(),
            arguments: args.to_string(),
        },
        thought_signature: None,
        extra: BTreeMap::new(),
    }
}

fn ctx_for(cwd: PathBuf) -> ToolContext {
    ToolContext {
        session_id: "ext-sess-1".to_string(),
        task_id: "ext-task-1".to_string(),
        platform: "desktop".to_string(),
        cwd,
        cancel_token: CancellationToken::new(),
        is_subagent: false,
        is_background_review: false,
    }
}

#[derive(Default)]
struct InMemoryCronStore {
    jobs: Mutex<BTreeMap<String, CronJobRecord>>,
}

#[async_trait]
impl CronStore for InMemoryCronStore {
    async fn list_jobs(&self) -> Result<Vec<CronJobRecord>> {
        Ok(self.jobs.lock().values().cloned().collect())
    }

    async fn get_job(&self, id: &str) -> Result<Option<CronJobRecord>> {
        Ok(self.jobs.lock().get(id).cloned())
    }

    async fn upsert_job(&self, job: CronJobRecord) -> Result<CronJobRecord> {
        self.jobs.lock().insert(job.id.clone(), job.clone());
        Ok(job)
    }

    async fn delete_job(&self, id: &str) -> Result<bool> {
        Ok(self.jobs.lock().remove(id).is_some())
    }
}

struct MockVisionAux;

#[async_trait]
impl AuxiliaryLlm for MockVisionAux {
    async fn call_llm(&self, request: AuxiliaryLlmRequest) -> Result<Message> {
        Ok(Message::assistant(format!(
            "analyzed:{}:msgs={}",
            request.task,
            request.messages.len()
        )))
    }
}

/// Start a local native Rust WebSocket Chrome DevTools Protocol (CDP) mock server.
async fn start_mock_cdp_ws_server() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let Ok(mut ws) = accept_async(stream).await else {
                    return;
                };
                while let Some(Ok(WsMessage::Text(txt))) = ws.next().await {
                    let Ok(req) = serde_json::from_str::<Value>(&txt) else {
                        continue;
                    };
                    let id = req.get("id").and_then(Value::as_u64).unwrap_or(0);
                    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                    let result = match method {
                        "Page.navigate" => json!({ "frameId": "frame-1" }),
                        "Runtime.evaluate" => {
                            json!({ "result": { "type": "string", "value": "cdp-eval-ok" } })
                        }
                        "Page.handleJavaScriptDialog" => json!({ "handled": true }),
                        _ => json!({ "echo_method": method }),
                    };
                    let resp = json!({ "id": id, "result": result });
                    let _ = ws.send(WsMessage::Text(resp.to_string().into())).await;
                }
            });
        }
    });
    (format!("ws://{addr}/devtools/page/1"), handle)
}

#[tokio::test]
async fn test_all_60_builtin_tools_registered_and_fase6d_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let workdir = tmp.path().join("work");
    std::fs::create_dir_all(&workdir).unwrap();
    let media_dir = tmp.path().join("media");

    // 1. Mock HTTP server for image_gen, video_gen, tts, computer_use, discord, discord_admin.
    let mock_http = MockServer::start().await;
    let fake_png_b64 = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nFAKE");
    let fake_mp4_b64 = base64::engine::general_purpose::STANDARD.encode(b"FAKE_MP4_BYTES");

    Mock::given(method("POST"))
        .and(path("/images/generations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{ "b64_json": fake_png_b64 }]
        })))
        .mount(&mock_http)
        .await;
    Mock::given(method("POST"))
        .and(path("/videos/generations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "b64_mp4": fake_mp4_b64
        })))
        .mount(&mock_http)
        .await;
    Mock::given(method("POST"))
        .and(path("/audio/speech"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"ID3FAKE_MP3".to_vec()))
        .mount(&mock_http)
        .await;
    Mock::given(method("POST"))
        .and(path("/action"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "ok", "screenshot_b64": "AAAA"
        })))
        .mount(&mock_http)
        .await;
    Mock::given(method("GET"))
        .and(path("/channels/ch1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": "m1", "content": "hello discord" }
        ])))
        .mount(&mock_http)
        .await;
    Mock::given(method("GET"))
        .and(path("/guilds/g1/channels"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": "ch1", "name": "general" }
        ])))
        .mount(&mock_http)
        .await;

    // 2. Mock WebSocket CDP server for browser_* tools.
    let (cdp_url, cdp_task) = start_mock_cdp_ws_server().await;

    // 3. Shared stores & dependencies.
    let db = Arc::new(SessionDb::open_in_memory().unwrap());
    let mut mem = MemoryStore::with_defaults(tmp.path().join("memories"));
    mem.load_from_disk().unwrap();
    let backend = Arc::new(LocalBackend::new(&workdir));
    let connectors_store = Arc::new(ConnectorsStore::new());
    connectors_store.seed_connector(ConnectorRecord {
        id: "github".to_string(),
        name: "GitHub".to_string(),
        connected: true,
        auth_url: Some("https://github.com/login/oauth".to_string()),
    });
    connectors_store.seed_catalog_item(CatalogItem {
        id: "linear-plugin".to_string(),
        kind: "plugin".to_string(),
        installed: false,
        description: "Linear tracker".to_string(),
    });
    let desktop_bridge = Arc::new(LocalDesktopUiBridge::new());

    let registry = ToolRegistry::new();
    let all_names = register_all_builtin_tools(
        &registry,
        CoreToolDeps {
            backend: Arc::clone(&backend) as Arc<dyn hermes_sandbox::TerminalBackend>,
            memory: Arc::new(Mutex::new(mem)),
            session_db: db,
            skill_roots: Vec::new(),
            skills_create_dir: tmp.path().join("skills"),
            guard_agent_created_skills: true,
            approval_gate: None,
            subagent_runner: None,
            auxiliary_llm: Some(Arc::new(MockVisionAux)),
            clarify_handler: None,
            todo_store: Arc::new(TodoStore::new()),
            web_search_base_url: None,
        },
        ExtendedToolDeps {
            backend: backend as Arc<dyn hermes_sandbox::TerminalBackend>,
            auxiliary_llm: Some(Arc::new(MockVisionAux)),
            cron_store: Some(Arc::new(InMemoryCronStore::default())),
            media_output_dir: media_dir.clone(),
            image_api_base_url: Some(mock_http.uri()),
            image_api_key: Some("k-img".to_string()),
            video_api_base_url: Some(mock_http.uri()),
            video_api_key: Some("k-vid".to_string()),
            tts_api_base_url: Some(mock_http.uri()),
            tts_api_key: Some("k-tts".to_string()),
            browser_cdp_ws_url: Some(cdp_url),
            browser_vault_path: tmp.path().join("vault.json"),
            browser_vault_passphrase: "test-vault-passphrase".to_string(),
            cua_driver_url: Some(mock_http.uri()),
            cua_api_token: Some("k-cua".to_string()),
            connectors_store,
            discord_api_base_url: Some(mock_http.uri()),
            discord_bot_token: Some("bot-token-123".to_string()),
            kanban_db_path: tmp.path().join("kanban.json"),
            desktop_bridge: Some(Arc::clone(&desktop_bridge)
                as Arc<dyn hermes_tools::builtin::desktop::DesktopUiBridge>),
        },
    )
    .unwrap();

    // Assert exact 60 built-in tools registered!
    assert_eq!(
        all_names.len(),
        60,
        "expected 60 built-in tools, got {}",
        all_names.len()
    );

    let ctx = ctx_for(workdir.clone());

    // --- cronjob_manage ---
    let c1 = registry
        .dispatch(
            &call("cr1", "cronjob_manage", json!({"action": "create", "job_id": "j1", "schedule": "*/5 * * * *", "prompt": "check health"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!c1.is_error);
    let c2 = registry
        .dispatch(
            &call(
                "cr2",
                "cronjob_manage",
                json!({"action": "pause", "job_id": "j1"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(c2.content.as_text().contains("\"paused\""));
    let c3 = registry
        .dispatch(
            &call(
                "cr3",
                "cronjob_manage",
                json!({"action": "remove", "job_id": "j1"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(c3.content.as_text().contains("\"removed\""));

    // --- execute_code ---
    let ec = registry
        .dispatch(
            &call(
                "ec1",
                "execute_code",
                json!({"language": "shell", "code": "echo ptc_exec_ok"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!ec.is_error);
    assert!(ec.content.as_text().contains("ptc_exec_ok"));

    // --- vision_analyze & video_analyze ---
    std::fs::write(workdir.join("sample.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    std::fs::write(workdir.join("clip.mp4"), b"MP4").unwrap();
    let vis = registry
        .dispatch(
            &call(
                "v1",
                "vision_analyze",
                json!({"image_url": "sample.png", "question": "What?"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!vis.is_error);
    assert!(vis.content.as_text().contains("analyzed:vision_analyze"));
    let vid = registry
        .dispatch(
            &call("v2", "video_analyze", json!({"video_url": "clip.mp4"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!vid.is_error);
    assert!(vid.content.as_text().contains("analyzed:video_analyze"));

    // --- image_generate, video_generate, text_to_speech ---
    let ig = registry
        .dispatch(
            &call("mg1", "image_generate", json!({"prompt": "a rust crab"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!ig.is_error, "image_generate: {}", ig.content.as_text());
    let ig_path = serde_json::from_str::<Value>(&ig.content.as_text()).unwrap()["path"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(PathBuf::from(ig_path).exists());

    let vg = registry
        .dispatch(
            &call("mg2", "video_generate", json!({"prompt": "waves"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!vg.is_error);
    assert!(vg.content.as_text().contains(".mp4"));

    let tts = registry
        .dispatch(
            &call("tts1", "text_to_speech", json!({"text": "hello hermes"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!tts.is_error);
    assert!(tts.content.as_text().contains(".mp3"));

    // --- browser_exec, browser_cdp, browser_dialog, browser_vault ---
    let bx = registry
        .dispatch(
            &call(
                "b1",
                "browser_exec",
                json!({"url": "https://example.com", "expression": "document.title"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!bx.is_error, "browser_exec: {}", bx.content.as_text());
    assert!(bx.content.as_text().contains("cdp-eval-ok"));

    let bc = registry
        .dispatch(
            &call("b2", "browser_cdp", json!({"method": "Browser.getVersion"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!bc.is_error);
    assert!(bc.content.as_text().contains("Browser.getVersion"));

    let bd = registry
        .dispatch(&call("b3", "browser_dialog", json!({"accept": true})), &ctx)
        .await
        .unwrap();
    assert!(!bd.is_error);
    assert!(bd.content.as_text().contains("\"handled\":true"));

    let bv1 = registry
        .dispatch(
            &call("b4", "browser_vault", json!({"action": "store", "domain": "github.com", "username": "alice", "password": "s3cr3t_password"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!bv1.is_error);
    let bv2 = registry
        .dispatch(
            &call("b5", "browser_vault", json!({"action": "list"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(bv2.content.as_text().contains("github.com"));
    assert!(!bv2.content.as_text().contains("s3cr3t_password"));

    // --- computer_use ---
    let cua = registry
        .dispatch(
            &call("cua1", "computer_use", json!({"action": "screenshot"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!cua.is_error);
    assert!(cua.content.as_text().contains("screenshot_b64"));

    // --- manage_connections & manage_catalog ---
    let mc = registry
        .dispatch(
            &call("mc1", "manage_connections", json!({"action": "list"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(mc.content.as_text().contains("github"));
    let mcat = registry
        .dispatch(
            &call(
                "mc2",
                "manage_catalog",
                json!({"action": "install", "id": "linear-plugin"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(mcat.content.as_text().contains("\"installed\":true"));

    // --- discord & discord_admin ---
    let d1 = registry
        .dispatch(
            &call(
                "d1",
                "discord",
                json!({"action": "fetch_messages", "channel_id": "ch1"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(d1.content.as_text().contains("hello discord"));
    let d2 = registry
        .dispatch(
            &call(
                "d2",
                "discord_admin",
                json!({"action": "list_channels", "guild_id": "g1"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(d2.content.as_text().contains("general"));

    // --- All 15 kanban_* tools ---
    let kb_create = registry
        .dispatch(
            &call(
                "k1",
                "kanban_create",
                json!({"task_id": "t1", "title": "Port Fase 6D"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!kb_create.is_error);
    let kb_create2 = registry
        .dispatch(
            &call(
                "k2",
                "kanban_create",
                json!({"task_id": "t2", "title": "Parent dep"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!kb_create2.is_error);

    for (name, args) in [
        ("kanban_show", json!({"task_id": "t1"})),
        ("kanban_list", json!({})),
        ("kanban_heartbeat", json!({"task_id": "t1"})),
        (
            "kanban_comment",
            json!({"task_id": "t1", "body": "progress update"}),
        ),
        ("kanban_link", json!({"task_id": "t1", "depends_on": "t2"})),
        (
            "kanban_attach",
            json!({"task_id": "t1", "path": "report.md"}),
        ),
        (
            "kanban_attach_url",
            json!({"task_id": "t1", "url": "https://example.test/pr/1"}),
        ),
        ("kanban_attachments", json!({"task_id": "t1"})),
        (
            "kanban_schedule",
            json!({"task_id": "t1", "schedule_at": "2026-12-26T00:00:00Z"}),
        ),
        (
            "kanban_block",
            json!({"task_id": "t1", "reason": "waiting on review"}),
        ),
        ("kanban_unblock", json!({"task_id": "t1"})),
        (
            "kanban_request_review",
            json!({"task_id": "t1", "summary": "ready"}),
        ),
        (
            "kanban_request_changes",
            json!({"task_id": "t1", "feedback": "add test"}),
        ),
        (
            "kanban_complete",
            json!({"task_id": "t1", "summary": "all green"}),
        ),
    ] {
        let r = registry
            .dispatch(&call(name, name, args), &ctx)
            .await
            .unwrap();
        assert!(!r.is_error, "{name} failed: {}", r.content.as_text());
    }

    // --- All 13 desktop / project / onboarding tools ---
    for (name, args) in [
        (
            "desktop_project",
            json!({"action": "switch", "name": "hermes-rs"}),
        ),
        ("setup_beat", json!({"beat": "welcome"})),
        ("read_terminal", json!({"terminal_id": "term1"})),
        ("close_terminal", json!({"terminal_id": "term1"})),
        ("desktop_preview", json!({"url": "http://localhost:3000"})),
        (
            "drive_preview",
            json!({"action": "click", "selector": "#btn"}),
        ),
        (
            "annotate_preview",
            json!({"selector": "#btn", "label": "Submit"}),
        ),
        ("read_window_below", json!({})),
        ("focus_pane", json!({"pane": "preview"})),
        (
            "react_to_message",
            json!({"message_id": "m1", "emoji": "🔥"}),
        ),
        ("gui_tour", json!({"step": "composer"})),
        ("show_tip", json!({"message": "Press Ctrl+K"})),
        ("set_theme", json!({"theme": "ares"})),
    ] {
        let r = registry
            .dispatch(&call(name, name, args), &ctx)
            .await
            .unwrap();
        assert!(!r.is_error, "{name} failed: {}", r.content.as_text());
    }
    assert_eq!(desktop_bridge.snapshot().get("theme"), Some(&json!("ares")));

    cdp_task.abort();
}

#[test]
fn test_session_rules_tools_media_onboarding_and_voice() {
    use hermes_tools::session_rules_tools::{
        HOSTED_DOCUMENT_LINE, OnboardingBeatState, OnboardingFacts, VOICE_TRANSCRIPT_METADATA_KEY,
        apply_onboarding_event, archive_refs_in_text, eligible_first_tasks,
        hosted_document_references, merge_voice_windows, merged_batch_display_metadata,
        without_voice_transcript,
    };

    // 1. media.py
    let tmp = tempfile::tempdir().unwrap();
    let sha = "a".repeat(64);
    let doc_path = tmp.path().join(&sha).join("spec.pdf");
    let payload = json!({
        "text": format!("hello{HOSTED_DOCUMENT_LINE}{}\nmore text", doc_path.display())
    });
    let refs = hosted_document_references("hosted:room-1", &payload, tmp.path());
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].sha256, sha);
    assert!(hosted_document_references("cli:1", &payload, tmp.path()).is_empty());

    let archives = archive_refs_in_text(&["see spillover/out_1.txt and cache/pruned/old_2.txt"]);
    assert!(archives.contains("cache/spillover/out_1.txt"));
    assert!(archives.contains("cache/pruned/old_2.txt"));

    // 2. onboarding_flow.py & onboarding_first_tasks.py
    let mut st = OnboardingBeatState::default();
    for beat in ["name", "layout", "tour", "plugins", "connectors", "build"] {
        st = apply_onboarding_event(st, beat, "answered", Some(json!("ok")));
    }
    assert_eq!(st.phase, "complete");

    let facts = OnboardingFacts {
        os: "macos".to_string(),
        arch: "arm64".to_string(),
        machine_kind: "laptop".to_string(),
        plugins: vec![],
        tours: true,
    };
    let tasks = eligible_first_tasks(&facts, &["nvidia-app".to_string()]);
    assert!(tasks.contains(&"hermes"));
    assert!(tasks.contains(&"games"));
    assert!(tasks.contains(&"macos-automation"));

    // 3. voice_transcripts.py
    let merged = merge_voice_windows(&["line1\nline2\nline3", "line2\nline3\nline4"]);
    assert_eq!(merged, "line1\nline2\nline3\nline4");

    let msg = json!({
        "role": "user",
        "display_metadata": {
            VOICE_TRANSCRIPT_METADATA_KEY: "spoken text",
            "surface": "desktop"
        }
    });
    let cleaned = without_voice_transcript(&msg);
    assert!(
        cleaned["display_metadata"]
            .get(VOICE_TRANSCRIPT_METADATA_KEY)
            .is_none()
    );
    assert_eq!(cleaned["display_metadata"]["surface"], "desktop");

    let batch_meta = merged_batch_display_metadata(&[
        json!({ VOICE_TRANSCRIPT_METADATA_KEY: "a\nb\nc", "surface": "desktop" }),
        json!({ VOICE_TRANSCRIPT_METADATA_KEY: "b\nc\nd", "surface": "desktop" }),
    ])
    .unwrap();
    assert_eq!(batch_meta[VOICE_TRANSCRIPT_METADATA_KEY], "a\nb\nc\nd");
    assert_eq!(batch_meta["surface"], "desktop");
}
