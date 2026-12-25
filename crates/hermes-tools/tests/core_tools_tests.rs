#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use hermes_memory::files::MemoryStore;
use hermes_memory::skills::{SkillSearchRoot, SkillTier};
use hermes_memory::sqlite::SessionDb;
use hermes_sandbox::local::LocalBackend;
use hermes_tools::approval::HermesApprovalGate;
use hermes_tools::builtin::clarify::{ClarifyHandler, ClarifyQuestion, ClarifyReply};
use hermes_tools::builtin::todo::TodoStore;
use hermes_tools::builtin::{CoreToolDeps, register_core_tools};
use hermes_tools::registry::ToolRegistry;
use hermes_types::Result;
use hermes_types::config::ApprovalsConfig;
use hermes_types::traits::{
    SubagentRunner, SubagentTaskRequest, SubagentTaskResult, ToolContext, ToolDispatcher,
};
use hermes_types::wire::{Message, ToolCall, ToolCallFunction};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tempfile::TempDir;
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
        session_id: "core-sess-1".to_string(),
        task_id: "core-task-1".to_string(),
        platform: "cli".to_string(),
        cwd,
        cancel_token: CancellationToken::new(),
        is_subagent: false,
        is_background_review: false,
    }
}

struct MockClarify;

#[async_trait]
impl ClarifyHandler for MockClarify {
    async fn ask(
        &self,
        questions: Vec<ClarifyQuestion>,
        _ctx: &ToolContext,
    ) -> Result<ClarifyReply> {
        let mut answers = BTreeMap::new();
        for q in questions {
            let pick = q
                .choices
                .as_ref()
                .and_then(|c| c.first())
                .cloned()
                .unwrap_or_else(|| "custom answer".to_string());
            answers.insert(q.qid, Value::String(pick));
        }
        Ok(ClarifyReply {
            answers,
            outcome: "answered".to_string(),
            notice: None,
        })
    }
}

struct MockSubagent;

#[async_trait]
impl SubagentRunner for MockSubagent {
    async fn delegate_task(
        &self,
        request: SubagentTaskRequest,
        _parent_ctx: &ToolContext,
    ) -> Result<SubagentTaskResult> {
        Ok(SubagentTaskResult {
            task_id: "sub-1".to_string(),
            summary: format!("completed:{}", request.goal),
            completed: true,
            structured_output: None,
            error: None,
        })
    }

    async fn cancel_children(&self, _parent_session_id: &str) {}
}

#[tokio::test]
async fn test_all_16_core_builtin_tools_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let workdir = tmp.path().join("work");
    std::fs::create_dir_all(&workdir).unwrap();
    let mem_dir = tmp.path().join("memories");
    let skills_dir = tmp.path().join("skills");
    std::fs::create_dir_all(&skills_dir).unwrap();

    // Start local wiremock for web_search & web_extract.
    let mock_web = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [
                { "title": "Hermes Rust", "url": "https://example.test/hermes", "content": "Fast Rust agent" }
            ]
        })))
        .mount(&mock_web)
        .await;
    Mock::given(method("GET"))
        .and(path("/article"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html")
                .set_body_string(
                    "<html><body><h1>Title</h1><script>evil()</script><p>Hello &amp; world</p></body></html>",
                ),
        )
        .mount(&mock_web)
        .await;

    let db = Arc::new(SessionDb::open_in_memory().unwrap());
    db.create_session(
        "past-sess",
        "cli",
        Some("cli"),
        None,
        None,
        Some("test-model"),
        None,
        None,
    )
    .unwrap();
    db.append_message(
        "past-sess",
        &Message::user("We discussed quantum bananas in Rust"),
    )
    .unwrap();

    let mut mem = MemoryStore::with_defaults(&mem_dir);
    mem.load_from_disk().unwrap();
    let shared_mem = Arc::new(Mutex::new(mem));

    let backend = Arc::new(LocalBackend::new(&workdir));
    let gate = Arc::new(HermesApprovalGate::from_config(
        &ApprovalsConfig::default(),
        None,
        None,
    ));

    let registry = ToolRegistry::new();
    let registered = register_core_tools(
        &registry,
        CoreToolDeps {
            backend,
            memory: Arc::clone(&shared_mem),
            session_db: Arc::clone(&db),
            skill_roots: vec![SkillSearchRoot {
                tier: SkillTier::CreateDir,
                path: skills_dir.clone(),
            }],
            skills_create_dir: skills_dir.clone(),
            guard_agent_created_skills: true,
            approval_gate: Some(gate),
            subagent_runner: Some(Arc::new(MockSubagent)),
            auxiliary_llm: None,
            clarify_handler: Some(Arc::new(MockClarify)),
            todo_store: Arc::new(TodoStore::new()),
            web_search_base_url: Some(mock_web.uri()),
        },
    )
    .unwrap();
    assert_eq!(registered.len(), 16);

    let ctx = ctx_for(workdir.clone());

    // 1-4. file tools: write_file, read_file, patch (replace + V4A), search_files.
    let w = registry
        .dispatch(
            &call(
                "f1",
                "write_file",
                json!({"path": "notes.txt", "content": "alpha\nbeta\ngamma\n"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!w.is_error, "write_file error: {}", w.content.as_text());

    let r = registry
        .dispatch(
            &call(
                "f2",
                "read_file",
                json!({"path": "notes.txt", "offset": 2, "limit": 2}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!r.is_error);
    assert!(r.content.as_text().contains("2|beta"));

    let p1 = registry
        .dispatch(
            &call(
                "f3",
                "patch",
                json!({"path": "notes.txt", "old_string": "beta", "new_string": "BETA_UPDATED"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!p1.is_error);

    let v4a = "*** Begin Patch\n*** Update File: notes.txt\n@@\n alpha\n-BETA_UPDATED\n+BETA_V4A\n gamma\n*** End Patch\n";
    let p2 = registry
        .dispatch(
            &call("f4", "patch", json!({"mode": "patch", "patch": v4a})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!p2.is_error, "v4a error: {}", p2.content.as_text());
    assert!(
        std::fs::read_to_string(workdir.join("notes.txt"))
            .unwrap()
            .contains("BETA_V4A")
    );

    let sf = registry
        .dispatch(
            &call(
                "f5",
                "search_files",
                json!({"pattern": "BETA_V4A", "file_glob": "*.txt"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!sf.is_error);
    assert!(sf.content.as_text().contains("BETA_V4A"));

    // 5-6. terminal + process_manage (including approval gate hardline block).
    let term_ok = registry
        .dispatch(
            &call("t1", "terminal", json!({"command": "echo hermes_term_ok"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!term_ok.is_error);
    assert!(term_ok.content.as_text().contains("hermes_term_ok"));

    let term_denied = registry
        .dispatch(
            &call("t2", "terminal", json!({"command": "rm -rf /"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(term_denied.is_error);
    assert!(term_denied.content.as_text().contains("denied"));

    let bg = registry
        .dispatch(
            &call(
                "t3",
                "terminal",
                json!({"command": "echo bg_hello", "background": true}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!bg.is_error);
    let bg_json: Value = serde_json::from_str(&bg.content.as_text()).unwrap();
    let proc_id = bg_json["session_id"].as_str().unwrap().to_string();

    let wait_res = registry
        .dispatch(
            &call(
                "t4",
                "process_manage",
                json!({"action": "wait", "session_id": proc_id, "timeout": 10}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!wait_res.is_error);
    assert!(wait_res.content.as_text().contains("bg_hello"));

    // 7-8. web_search + web_extract.
    let ws = registry
        .dispatch(
            &call("w1", "web_search", json!({"query": "hermes rust"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!ws.is_error);
    assert!(ws.content.as_text().contains("Hermes Rust"));

    let we = registry
        .dispatch(
            &call(
                "w2",
                "web_extract",
                json!({"url": format!("{}/article", mock_web.uri())}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!we.is_error);
    let we_text = we.content.as_text();
    assert!(we_text.contains("# Title"));
    assert!(we_text.contains("Hello & world"));
    assert!(!we_text.contains("evil()"));

    // 9-11. skills: skill_manage, skills_list, skill_view + repeat-view dedup.
    let sm = registry
        .dispatch(
            &call(
                "sk1",
                "skill_manage",
                json!({
                    "action": "create",
                    "name": "rust-tips",
                    "content": "---\nname: rust-tips\ndescription: Idiomatic Rust tips\n---\nAlways avoid unwrap in prod."
                }),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!sm.is_error, "skill_manage error: {}", sm.content.as_text());

    let sl = registry
        .dispatch(&call("sk2", "skills_list", json!({})), &ctx)
        .await
        .unwrap();
    assert!(!sl.is_error);
    assert!(sl.content.as_text().contains("rust-tips"));

    let sv1 = registry
        .dispatch(
            &call("sk3", "skill_view", json!({"name": "rust-tips"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!sv1.is_error);
    assert!(sv1.content.as_text().contains("Always avoid unwrap"));

    let sv2 = registry
        .dispatch(
            &call("sk4", "skill_view", json!({"name": "rust-tips"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!sv2.is_error);
    assert!(sv2.content.as_text().contains("\"deduplicated\":true"));

    // 12. memory tool.
    let mem_res = registry
        .dispatch(
            &call(
                "m1",
                "memory",
                json!({"target": "memory", "action": "add", "content": "User prefers concise Rust code."}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!mem_res.is_error);
    assert!(
        std::fs::read_to_string(mem_dir.join("MEMORY.md"))
            .unwrap()
            .contains("concise Rust code")
    );

    // 13. session_search tool (FTS5).
    let ss = registry
        .dispatch(
            &call("ss1", "session_search", json!({"query": "quantum bananas"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!ss.is_error);
    assert!(ss.content.as_text().contains("past-sess"));

    // 14. todo_list tool.
    let td1 = registry
        .dispatch(
            &call(
                "td1",
                "todo_list",
                json!({"todos": [{"id": "1", "content": "Ship Fase 6C", "status": "in_progress"}]}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!td1.is_error);
    assert!(td1.content.as_text().contains("\"revision\":1"));

    // 15. clarify tool (strips "(Recommended)" from user_response).
    let cl = registry
        .dispatch(
            &call(
                "cl1",
                "clarify",
                json!({
                    "questions": [{
                        "question": "Pick a runtime",
                        "choices": ["Tokio", "Async-std"]
                    }]
                }),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!cl.is_error);
    assert!(cl.content.as_text().contains("\"user_response\":\"Tokio\""));

    // 16. delegate_task tool.
    let dl = registry
        .dispatch(
            &call("dl1", "delegate_task", json!({"goal": "audit crates"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!dl.is_error);
    assert!(dl.content.as_text().contains("completed:audit crates"));
}
