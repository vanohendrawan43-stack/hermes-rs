#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Wave 4 Windows TUI, UTF-8/BOM & Usability Hardening Regression Tests:
//! 1. Windows `KeyEventKind::Press` + `KeyEventKind::Release` pair produces single characters
//!    ("halo", NOT "hhaalloo"), single Backspace, single Enter, and safe UTF-8/emoji cursor edits.
//! 2. `HermesConfig::load_from_path` & `load_dotenv_file` strip UTF-8 BOM (`\xEF\xBB\xBF`),
//!    plus `scripts/install.ps1` uses UTF-8 without BOM (`UTF8Encoding($false)`).
//! 3. `render_tui` splits multiline + `\r\n` + control chars cleanly with intact right border `|`,
//!    auto-scrolls to newest lines, and `PageUp`/`PageDown` toggle `auto_follow` & `scroll_offset`.
//! 4. `StreamingThinkScrubber` with Unicode / multi-byte chars (including case-expanding `İ` and
//!    emoji) never panics or produces `\u{FFFD}`.
//! 5. `hermes model show` reports `effective_base_url` from `OPENAI_BASE_URL` in `.env`
//!    (not the hardcoded default OpenRouter URL).

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use hermes_cli::cli::Commands;
use hermes_cli::skins::TerminalPolarity;
use hermes_cli::slash::SlashSessionState;
use hermes_cli::subcommands::execute_subcommand;
use hermes_cli::tui::{TranscriptEntry, TuiAction, TuiApp, render};
use hermes_core::sanitize::StreamingThinkScrubber;
use hermes_types::config::{HermesConfig, load_dotenv_file};
use hermes_types::paths::HermesPaths;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tempfile::TempDir;

fn sample_slash_state() -> SlashSessionState {
    SlashSessionState {
        session_id: "sess_wave4".to_string(),
        model: "test-model".to_string(),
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

fn key_with_kind(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> KeyEvent {
    KeyEvent {
        code,
        modifiers,
        kind,
        state: KeyEventState::NONE,
    }
}

#[test]
fn test_wave4_windows_double_keystroke_filter_and_utf8_emoji_composer() {
    let mut app = TuiApp::new(
        Some("default"),
        TerminalPolarity::Dark,
        sample_slash_state(),
    );

    // Simulate Windows crossterm sending Press + Release for every character of "halo".
    for ch in "halo".chars() {
        app.handle_key_event(key_with_kind(
            KeyCode::Char(ch),
            KeyModifiers::NONE,
            KeyEventKind::Press,
        ));
        app.handle_key_event(key_with_kind(
            KeyCode::Char(ch),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
    }
    assert_eq!(
        app.composer.buffer, "halo",
        "Release events must be ignored"
    );

    // Backspace Press + Release must delete only 1 character ("hal").
    app.handle_key_event(key_with_kind(
        KeyCode::Backspace,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    ));
    app.handle_key_event(key_with_kind(
        KeyCode::Backspace,
        KeyModifiers::NONE,
        KeyEventKind::Release,
    ));
    assert_eq!(app.composer.buffer, "hal");

    // Multi-byte UTF-8 + emoji cursor editing (Left, insert, Delete, Home, End) must never panic.
    app.handle_key_event(key_with_kind(
        KeyCode::Char('🚀'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    ));
    app.handle_key_event(key_with_kind(
        KeyCode::Char('✨'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    ));
    assert_eq!(app.composer.buffer, "hal🚀✨");

    app.handle_key_event(key_with_kind(
        KeyCode::Left,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    ));
    app.handle_key_event(key_with_kind(
        KeyCode::Char('!'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    ));
    assert_eq!(app.composer.buffer, "hal🚀!✨");

    app.handle_key_event(key_with_kind(
        KeyCode::Delete,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    ));
    assert_eq!(app.composer.buffer, "hal🚀!");

    // Enter Press + Release submits once only.
    let a1 = app.handle_key_event(key_with_kind(
        KeyCode::Enter,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    ));
    let a2 = app.handle_key_event(key_with_kind(
        KeyCode::Enter,
        KeyModifiers::NONE,
        KeyEventKind::Release,
    ));
    assert_eq!(a1, TuiAction::SubmitPrompt("hal🚀!".to_string()));
    assert_eq!(a2, TuiAction::None);
}

#[test]
fn test_wave4_utf8_bom_config_and_dotenv_loading_and_install_ps1() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.yaml");
    let env_path = tmp.path().join(".env");

    // Write UTF-8 WITH BOM (`EF BB BF`) exactly as Windows PowerShell 5.1 `Out-File -Encoding utf8` does.
    let mut yaml_bytes = vec![0xEF, 0xBB, 0xBF];
    yaml_bytes.extend_from_slice(
        b"_config_version: 61\nmodel:\n  default: bom-model\n  provider: openai\n",
    );
    std::fs::write(&cfg_path, yaml_bytes).unwrap();

    let mut env_bytes = vec![0xEF, 0xBB, 0xBF];
    env_bytes.extend_from_slice(
        b"OPENAI_BASE_URL=https://9.bsoel.com/v1\r\nOPENAI_API_KEY=sk-bom-ok\r\n",
    );
    std::fs::write(&env_path, env_bytes).unwrap();

    let cfg = HermesConfig::load_from_path(&cfg_path).unwrap();
    assert_eq!(cfg.model.default, "bom-model");
    assert_eq!(cfg.model.provider, "openai");

    let env_map = load_dotenv_file(&env_path).unwrap();
    assert_eq!(
        env_map.get("OPENAI_BASE_URL").map(String::as_str),
        Some("https://9.bsoel.com/v1")
    );
    assert_eq!(
        env_map.get("OPENAI_API_KEY").map(String::as_str),
        Some("sk-bom-ok")
    );

    // Verify `scripts/install.ps1` writes UTF-8 without BOM.
    let ps1_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("scripts")
        .join("install.ps1");
    let ps1 = std::fs::read_to_string(&ps1_path).unwrap();
    assert!(
        ps1.contains("UTF8Encoding($false)"),
        "install.ps1 must write UTF-8 without BOM"
    );
    assert!(
        !ps1.contains("-Encoding UTF8"),
        "install.ps1 must not use PS 5.1 `-Encoding UTF8` (which writes BOM)"
    );
}

#[test]
fn test_wave4_tui_multiline_border_integrity_auto_scroll_and_page_navigation() {
    let mut app = TuiApp::new(
        Some("default"),
        TerminalPolarity::Dark,
        sample_slash_state(),
    );
    assert!(app.auto_follow);

    // Push 25 multiline entries with `\r\n` and control chars so viewport overflows and must auto-scroll.
    for i in 0..25 {
        app.transcript.push(TranscriptEntry {
            role: "assistant".to_string(),
            text: format!("Line {i} first\r\nLine {i} second\x07\tindented"),
            thinking: None,
        });
    }
    app.streaming_visible = "Final streaming line\r\nwith latest token!".to_string();

    let backend = TestBackend::new(90, 24);
    let mut term = Terminal::new(backend).unwrap();
    term.draw(|f| render::render_tui(f, &app)).unwrap();

    let buf = term.backend().buffer();
    let mut rendered = String::new();
    for y in 0..24 {
        for x in 0..90 {
            rendered.push_str(buf[(x, y)].symbol());
        }
        rendered.push('\n');
    }
    // Auto-scroll must display the latest streaming line at the bottom of the viewport.
    assert!(
        rendered.contains("with latest token!"),
        "auto-scroll must show latest streamed line; rendered:\n{rendered}"
    );
    // Right border of the viewport box (x = 89) must stay intact `│` on viewport rows (rows 2..16).
    for y in 2..16 {
        let sym = buf[(89, y)].symbol();
        assert_eq!(
            sym, "│",
            "right border shifted/corrupted at row {y}: got '{sym}'"
        );
    }

    // PageUp disables auto_follow and increases scroll_offset; PageDown back to 0 re-enables auto_follow.
    app.handle_key_event(key_with_kind(
        KeyCode::PageUp,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    ));
    assert!(!app.auto_follow);
    assert_eq!(app.scroll_offset, 5);

    app.handle_key_event(key_with_kind(
        KeyCode::PageDown,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    ));
    assert_eq!(app.scroll_offset, 0);
    assert!(app.auto_follow);
}

#[test]
fn test_wave4_streaming_think_scrubber_unicode_case_expanding_safety() {
    let mut scrubber = StreamingThinkScrubber::new();
    // Turkish dotted capital İ (2 bytes -> 3 bytes under Unicode `to_lowercase()`) + emoji + CJK + `<think>`.
    let chunks = [
        "İstanbul 🚀\n",
        "<thi",
        "nk>secret ",
        "İçerik 思考</th",
        "ink>Halo dunia! 🎉",
    ];
    let mut visible = String::new();
    for ch in chunks {
        visible.push_str(&scrubber.feed(ch));
    }
    visible.push_str(&scrubber.flush());
    assert!(visible.contains("İstanbul"));
    assert!(visible.contains("🚀"));
    assert!(visible.contains("Halo dunia! 🎉"));
    assert!(!visible.contains("secret"));
    assert!(!visible.contains('\u{FFFD}'));
}

#[tokio::test]
async fn test_wave4_hermes_model_show_reports_effective_openai_base_url() {
    let tmp = TempDir::new().unwrap();
    let paths = HermesPaths::from_home(tmp.path().to_path_buf());
    std::fs::write(
        paths.env_path(),
        "OPENAI_BASE_URL=https://9.bsoel.com/v1\nOPENAI_API_KEY=sk-test\n",
    )
    .unwrap();
    let mut cfg = HermesConfig::default();

    let out = execute_subcommand(
        &Commands::Model {
            args: vec!["show".to_string()],
        },
        &paths,
        &mut cfg,
    )
    .await
    .unwrap();
    assert!(
        out.contains("effective_base_url=https://9.bsoel.com/v1"),
        "expected effective OPENAI_BASE_URL, got: {out}"
    );
    assert!(out.contains("api_mode=chat_completions"));
}
