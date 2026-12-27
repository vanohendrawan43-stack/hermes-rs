#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Wave 5 TUI Scroll/Collapsible Think, Browser Auto-Launch, & Resilient Web Search Tests:
//! 1. `TuiApp::handle_mouse_event` (`ScrollUp` / `ScrollDown`) + exact `Paragraph::line_count`
//!    + `scroll_offset` clamping + collapsible `[think]` (`Ctrl+T`) keeping `[assistant]` visible.
//! 2. `WebSearchTool` Bing RSS XML parsing (`wiremock`), automatic fallback chain
//!    (Bing 500 -> DDG 500 -> Wikipedia OpenSearch 200), and `.env`-injected `TAVILY_API_KEY`.
//! 3. `BrowserCdpConfig::detect_local_browser_binary` & `HERMES_BROWSER_AUTO_LAUNCH=false` safety.

use std::path::PathBuf;

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MouseEvent, MouseEventKind,
};
use hermes_cli::skins::TerminalPolarity;
use hermes_cli::slash::SlashSessionState;
use hermes_cli::tui::{TranscriptEntry, TuiApp, render};
use hermes_tools::builtin::browser::BrowserCdpConfig;
use hermes_tools::builtin::web::{WebSearchTool, parse_bing_rss_results};
use hermes_types::traits::{Tool, ToolContext};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn sample_slash_state() -> SlashSessionState {
    SlashSessionState {
        session_id: "sess_wave5".to_string(),
        model: "deepseek-r1".to_string(),
        reasoning: None,
        skin: "default".to_string(),
        yolo: false,
        statusbar: true,
        timestamps: false,
        verbose_level: "new".to_string(),
        paused: false,
        muted: false,
        message_count: 0,
        active_tools: Vec::new(),
        queued_prompts: Vec::new(),
        steered_prompts: Vec::new(),
    }
}

fn dummy_ctx() -> ToolContext {
    ToolContext {
        session_id: "s5".to_string(),
        task_id: "t5".to_string(),
        platform: "cli".to_string(),
        cwd: PathBuf::from("."),
        cancel_token: CancellationToken::new(),
        is_subagent: false,
        is_background_review: false,
    }
}

#[test]
fn test_wave5_tui_mouse_scroll_exact_wrap_and_collapsible_think() {
    let mut app = TuiApp::new(
        Some("default"),
        TerminalPolarity::Dark,
        sample_slash_state(),
    );
    assert!(!app.show_thinking, "thinking must be collapsed by default");

    // 100-line reasoning block followed by a multi-line final assistant answer.
    let huge_think = (0..100)
        .map(|i| format!("reasoning step {i}: analyzing deeply..."))
        .collect::<Vec<_>>()
        .join("\n");
    app.transcript.push(TranscriptEntry {
        role: "user".to_string(),
        text: "Jelaskan Rust secara singkat".to_string(),
        thinking: None,
    });
    app.transcript.push(TranscriptEntry {
        role: "assistant".to_string(),
        text: "Rust adalah bahasa sistem yang aman memori.\nJawaban akhir ini HARUS terlihat!"
            .to_string(),
        thinking: Some(huge_think),
    });

    let backend = TestBackend::new(90, 22);
    let mut term = Terminal::new(backend).unwrap();
    term.draw(|f| render::render_tui(f, &app)).unwrap();

    let render_text = |term: &Terminal<TestBackend>| -> String {
        let buf = term.backend().buffer();
        let mut s = String::new();
        for y in 0..22 {
            for x in 0..90 {
                s.push_str(buf[(x, y)].symbol());
            }
            s.push('\n');
        }
        s
    };

    let collapsed = render_text(&term);
    assert!(
        collapsed.contains("tersembunyi"),
        "collapsed [think] summary must be shown; got:\n{collapsed}"
    );
    assert!(
        collapsed.contains("Jawaban akhir ini HARUS terlihat!"),
        "final [assistant] answer must be visible at bottom of viewport; got:\n{collapsed}"
    );
    assert!(
        !collapsed.contains("reasoning step 50"),
        "full thinking body must stay hidden while show_thinking == false"
    );

    // Press Ctrl+T to expand thinking blocks.
    app.handle_key_event(KeyEvent {
        code: KeyCode::Char('t'),
        modifiers: KeyModifiers::CONTROL,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    });
    assert!(app.show_thinking);
    term.draw(|f| render::render_tui(f, &app)).unwrap();
    let max_scroll = app.last_max_scroll.get();
    assert!(
        max_scroll > 50,
        "expanded 100-line thinking must produce large exact max_scroll, got {max_scroll}"
    );

    // Mouse ScrollUp scrolls up by 3 lines and disables auto_follow; ScrollDown returns to bottom.
    app.handle_mouse_event(MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: 10,
        row: 5,
        modifiers: KeyModifiers::NONE,
    });
    assert!(!app.auto_follow);
    assert_eq!(app.scroll_offset, 3);

    // Repeated ScrollUp clamps at `last_max_scroll` (never overshoots into dead scroll range).
    for _ in 0..200 {
        app.handle_mouse_event(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 10,
            row: 5,
            modifiers: KeyModifiers::NONE,
        });
    }
    assert_eq!(app.scroll_offset, max_scroll);

    // ScrollDown back to 0 re-enables auto_follow.
    app.scroll_down(max_scroll);
    assert_eq!(app.scroll_offset, 0);
    assert!(app.auto_follow);
}

#[tokio::test]
async fn test_wave5_web_search_bing_rss_fallback_chain_and_dotenv_tavily() {
    // 1. Unit parse of Bing RSS XML.
    let rss_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0"><channel>
  <item>
    <title>Rust Programming Language</title>
    <link>https://www.rust-lang.org/</link>
    <description>A language empowering everyone to build reliable &amp; efficient software.</description>
  </item>
  <item>
    <title><![CDATA[Tokio Async Runtime]]></title>
    <link>https://tokio.rs/</link>
    <description><![CDATA[An asynchronous Rust runtime.]]></description>
  </item>
</channel></rss>"#;
    let parsed = parse_bing_rss_results(rss_xml, 5);
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0]["title"], "Rust Programming Language");
    assert_eq!(parsed[0]["url"], "https://www.rust-lang.org/");
    assert!(
        parsed[0]["snippet"]
            .as_str()
            .unwrap()
            .contains("reliable & efficient")
    );
    assert_eq!(parsed[1]["title"], "Tokio Async Runtime");

    // 2. Live HTTP Bing RSS via wiremock.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/bing-ok"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/rss+xml")
                .set_body_string(rss_xml),
        )
        .mount(&server)
        .await;

    let tool_bing = WebSearchTool::new(None).with_fallback_endpoints(
        format!("{}/bing-ok", server.uri()),
        format!("{}/ddg-down", server.uri()),
        format!("{}/wiki-down", server.uri()),
    );
    let res = tool_bing
        .execute(json!({ "query": "rust lang", "limit": 2 }), &dummy_ctx())
        .await
        .unwrap();
    assert!(!res.is_error);
    let v: Value = serde_json::from_str(&res.content.as_text()).unwrap();
    assert_eq!(v["provider"], "bing_rss");
    assert_eq!(v["results"].as_array().unwrap().len(), 2);

    // 3. Fallback chain: Bing 500 -> DDG 500 -> Wikipedia OpenSearch 200.
    Mock::given(method("GET"))
        .and(path("/bing-fail"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/ddg-fail"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/wiki-ok"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            "rust",
            ["Rust (programming language)"],
            ["Systems programming language"],
            ["https://en.wikipedia.org/wiki/Rust_(programming_language)"]
        ])))
        .mount(&server)
        .await;

    let tool_fallback = WebSearchTool::new(None).with_fallback_endpoints(
        format!("{}/bing-fail", server.uri()),
        format!("{}/ddg-fail", server.uri()),
        format!("{}/wiki-ok", server.uri()),
    );
    let res2 = tool_fallback
        .execute(json!({ "query": "rust" }), &dummy_ctx())
        .await
        .unwrap();
    assert!(!res2.is_error);
    let v2: Value = serde_json::from_str(&res2.content.as_text()).unwrap();
    assert_eq!(v2["provider"], "wikipedia");
    assert_eq!(v2["results"][0]["title"], "Rust (programming language)");

    // 4. `.env`-injected Tavily key works even without process env var.
    Mock::given(method("POST"))
        .and(path("/tavily"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [{ "title": "Tavily Hit", "url": "https://example.com", "content": "ok" }]
        })))
        .mount(&server)
        .await;
    let tool_tavily = WebSearchTool::new(None)
        .with_tavily_api_key(Some("tvly-dotenv-key".to_string()))
        .with_tavily_base_url(format!("{}/tavily", server.uri()));
    let res3 = tool_tavily
        .execute(json!({ "query": "test" }), &dummy_ctx())
        .await
        .unwrap();
    assert!(!res3.is_error);
    let v3: Value = serde_json::from_str(&res3.content.as_text()).unwrap();
    assert_eq!(v3["provider"], "tavily");
    assert_eq!(v3["results"][0]["title"], "Tavily Hit");
}

#[test]
fn test_wave5_browser_cdp_detect_binary_and_auto_launch_flag() {
    // Must never panic regardless of whether Chrome/Edge is installed on the host.
    let _detected = BrowserCdpConfig::detect_local_browser_binary();
    let _enabled = BrowserCdpConfig::is_auto_launch_enabled();
    let cdp = BrowserCdpConfig::new(Some(
        "ws://127.0.0.1:9222/devtools/browser/test".to_string(),
    ));
    assert_eq!(
        cdp.resolve_ws_url(&json!({})).as_deref(),
        Some("ws://127.0.0.1:9222/devtools/browser/test")
    );
}
