#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use assert_cmd::Command;
use hermes_memory::sqlite::SessionDb;
use hermes_types::config::DatabaseConfig;
use serde_json::json;
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// Multi-turn mock OpenAI Chat Completions SSE responder:
/// Turn 1: emits parallel tool calls (`write_file`, `terminal`, `memory`)
/// Turn 2: emits `read_file` to verify the written file
/// Turn 3: emits final assistant summary text and `finish_reason: "stop"`
struct MultiTurnSseResponder {
    turn: Arc<AtomicUsize>,
}

impl Respond for MultiTurnSseResponder {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        let step = self.turn.fetch_add(1, Ordering::SeqCst);
        let sse = match step {
            0 => {
                let tc1 = json!({
                    "choices": [{
                        "index": 0,
                        "delta": {
                            "role": "assistant",
                            "tool_calls": [
                                {
                                    "index": 0,
                                    "id": "call_write_1",
                                    "type": "function",
                                    "function": {
                                        "name": "write_file",
                                        "arguments": "{\"path\":\"hello_e2e.txt\",\"content\":\"hello from hermes-rs\"}"
                                    }
                                },
                                {
                                    "index": 1,
                                    "id": "call_term_1",
                                    "type": "function",
                                    "function": {
                                        "name": "terminal",
                                        "arguments": "{\"command\":\"echo e2e_terminal_ok\"}"
                                    }
                                },
                                {
                                    "index": 2,
                                    "id": "call_mem_1",
                                    "type": "function",
                                    "function": {
                                        "name": "memory",
                                        "arguments": "{\"target\":\"memory\",\"action\":\"add\",\"content\":\"E2E verified memory entry\"}"
                                    }
                                }
                            ]
                        },
                        "finish_reason": null
                    }]
                });
                let done = json!({
                    "choices": [{
                        "index": 0,
                        "delta": {},
                        "finish_reason": "tool_calls"
                    }]
                });
                format!("data: {tc1}\n\ndata: {done}\n\ndata: [DONE]\n\n")
            }
            1 => {
                let tc2 = json!({
                    "choices": [{
                        "index": 0,
                        "delta": {
                            "role": "assistant",
                            "tool_calls": [{
                                "index": 0,
                                "id": "call_read_1",
                                "type": "function",
                                "function": {
                                    "name": "read_file",
                                    "arguments": "{\"path\":\"hello_e2e.txt\"}"
                                }
                            }]
                        },
                        "finish_reason": null
                    }]
                });
                let done = json!({
                    "choices": [{
                        "index": 0,
                        "delta": {},
                        "finish_reason": "tool_calls"
                    }]
                });
                format!("data: {tc2}\n\ndata: {done}\n\ndata: [DONE]\n\n")
            }
            _ => {
                let final_chunk = json!({
                    "choices": [{
                        "index": 0,
                        "delta": {
                            "role": "assistant",
                            "content": "All E2E tools succeeded!"
                        },
                        "finish_reason": "stop"
                    }]
                });
                format!("data: {final_chunk}\n\ndata: [DONE]\n\n")
            }
        };

        ResponseTemplate::new(200)
            .insert_header("content-type", "text/event-stream")
            .set_body_string(sse)
    }
}

#[tokio::test]
async fn test_hermes_cli_single_shot_e2e_disk_memory_and_sqlite() {
    let tmp = TempDir::new().unwrap();
    let hermes_home = tmp.path().join("hermes_home");
    let workdir = tmp.path().join("workspace");
    std::fs::create_dir_all(&hermes_home).unwrap();
    std::fs::create_dir_all(&workdir).unwrap();

    let server = MockServer::start().await;
    let turn_counter = Arc::new(AtomicUsize::new(0));
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(MultiTurnSseResponder {
            turn: Arc::clone(&turn_counter),
        })
        .mount(&server)
        .await;

    let base_url = format!("{}/v1", server.uri());
    let bin_path = env!("CARGO_BIN_EXE_hermes");

    let output = tokio::task::spawn_blocking(move || {
        Command::new(bin_path)
            .current_dir(&workdir)
            .env("HERMES_HOME", &hermes_home)
            .env("OPENAI_API_KEY", "sk-e2e-mock-key")
            .args([
                "--yolo",
                "--provider",
                "openai",
                "--model",
                "gpt-4o-mini",
                "--base-url",
                &base_url,
                "chat",
                "-q",
                "Run E2E verification tools",
            ])
            .output()
            .unwrap()
    })
    .await
    .unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "hermes exited with {:?}\nstdout: {stdout}\nstderr: {stderr}",
        output.status
    );
    assert!(
        stdout.contains("All E2E tools succeeded!"),
        "unexpected stdout: {stdout}"
    );
    assert_eq!(turn_counter.load(Ordering::SeqCst), 3);

    // 1. Verify file written to disk.
    let written = std::fs::read_to_string(tmp.path().join("workspace/hello_e2e.txt")).unwrap();
    assert_eq!(written, "hello from hermes-rs");

    // 2. Verify MEMORY.md updated on disk.
    let mem_md =
        std::fs::read_to_string(tmp.path().join("hermes_home/memories/MEMORY.md")).unwrap();
    assert!(mem_md.contains("E2E verified memory entry"));

    // 3. Verify state.db persisted session & full tool loop transcript.
    let db = SessionDb::open(
        tmp.path().join("hermes_home/state.db"),
        &DatabaseConfig::default(),
    )
    .unwrap();
    let sessions = db.list_sessions(10, false).unwrap();
    assert_eq!(sessions.len(), 1);
    let msgs = db.get_messages(&sessions[0].id).unwrap();
    assert!(
        msgs.len() >= 6,
        "expected user + tool turns + final assistant in state.db, got {}",
        msgs.len()
    );
    let hits = db.search_messages("All E2E tools succeeded", 5).unwrap();
    assert!(!hits.is_empty());
}
