#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use hermes_desktop::files_core::{
    FileContentKind, extract_api_error_message, is_sensitive_path, list_workspace_dir,
    path_to_file_uri, read_workspace_file, strip_windows_verbatim_prefix, write_workspace_file,
};
use hermes_desktop::kanban_core::{add_comment, create_task, list_tasks_sorted, update_task};
use hermes_desktop::markdown::{
    InlineSpan, MarkdownBlock, compute_table_column_widths, parse_inline, parse_markdown,
    wrap_plain_text_lines,
};
use hermes_desktop::prefs::{DesktopPrefs, ThemeMode};
use hermes_tools::builtin::kanban::{KanbanStore, build_all_kanban_tools};
use hermes_types::paths::HermesPaths;
use hermes_types::traits::ToolContext;
use serde_json::json;

#[test]
fn test_markdown_parser_headings_lists_tables_and_code_blocks() {
    let sample = "\
# Heading One
## Heading Two
### Heading Three

Regular paragraph with **bold**, *italic*, and `inline_code`.

- Bullet A
- Bullet B

1. Step One
2. Step Two

| Name | Score |
| --- | --- |
| Rust | 100 |
| egui | 99 |

```rust
fn main() {
    println!(\"hello\");
}
```
";
    let blocks = parse_markdown(sample);
    assert!(
        blocks.iter().any(
            |b| matches!(b, MarkdownBlock::Heading { level: 1, text } if text == "Heading One")
        )
    );
    assert!(
        blocks.iter().any(
            |b| matches!(b, MarkdownBlock::Heading { level: 2, text } if text == "Heading Two")
        )
    );
    assert!(blocks.iter().any(
        |b| matches!(b, MarkdownBlock::Heading { level: 3, text } if text == "Heading Three")
    ));
    assert!(
        blocks
            .iter()
            .any(|b| matches!(b, MarkdownBlock::Paragraph(_)))
    );
    assert!(
        blocks
            .iter()
            .any(|b| matches!(b, MarkdownBlock::BulletList(items) if items.len() == 2))
    );
    assert!(
        blocks
            .iter()
            .any(|b| matches!(b, MarkdownBlock::NumberedList(items) if items.len() == 2))
    );
    assert!(blocks.iter().any(|b| matches!(
        b,
        MarkdownBlock::Table { headers, rows } if headers.len() == 2 && rows.len() == 2
    )));
    assert!(blocks.iter().any(|b| matches!(
        b,
        MarkdownBlock::CodeBlock { lang, code } if lang == "rust" && code.contains("println!")
    )));
}

#[test]
fn test_files_core_containment_and_atomic_write_without_bom() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    // Sensitive paths & traversal must be rejected fail-closed
    for bad in [
        "../outside.txt",
        ".env",
        "sub/.env.local",
        "token.json",
        "credentials.env",
        "private.key",
        ".git/config",
    ] {
        assert!(
            write_workspace_file(root, bad, "secret").is_err(),
            "write should reject {bad}"
        );
        assert!(
            read_workspace_file(root, bad).is_err(),
            "read should reject {bad}"
        );
    }
    assert!(is_sensitive_path(".env"));
    assert!(is_sensitive_path("keys/private.key"));
    assert!(is_sensitive_path(".git/config"));

    // Valid nested write & read works atomically without UTF-8 BOM
    write_workspace_file(root, "notes/hello.md", "# Hello\nWorld\n").unwrap();
    let raw_bytes = std::fs::read(root.join("notes/hello.md")).unwrap();
    assert!(
        !raw_bytes.starts_with(&[0xEF, 0xBB, 0xBF]),
        "written file must not contain UTF-8 BOM"
    );

    let read = read_workspace_file(root, "notes/hello.md").unwrap();
    assert_eq!(
        read.kind,
        FileContentKind::Text("# Hello\nWorld\n".to_string())
    );

    // Create a hidden .env on disk and confirm list_workspace_dir hides it
    std::fs::write(root.join(".env"), "API_KEY=secret").unwrap();
    let (_rel, entries) = list_workspace_dir(root, "").unwrap();
    assert!(entries.iter().any(|e| e.name == "notes" && e.is_dir));
    assert!(entries.iter().all(|e| e.name != ".env"));
}

#[tokio::test]
async fn test_kanban_core_two_way_sync_with_hermes_tools_kanban_store() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();

    let created = create_task(
        home,
        "Ship Native Desktop",
        "Pure Rust egui app",
        "todo",
        "high",
        vec!["desktop".to_string(), "rust".to_string()],
    )
    .unwrap();
    assert_eq!(created.status, "todo");

    let updated = update_task(
        home,
        &created.id,
        None,
        None,
        Some("in_progress"),
        None,
        None,
    )
    .unwrap();
    assert_eq!(updated.status, "in_progress");

    let commented = add_comment(home, &created.id, "desktop-user", "Looks great!").unwrap();
    assert_eq!(commented.comments.len(), 1);

    // Verify 100% 2-way compatibility with hermes-tools::builtin::kanban::KanbanStore via kanban_get tool
    let store = Arc::new(KanbanStore::new(home.join("kanban.json")));
    let tools = build_all_kanban_tools(store);
    let get_tool = tools
        .iter()
        .find(|t| t.name() == "kanban_show")
        .expect("kanban_show tool must exist");
    let ctx = ToolContext {
        session_id: "desktop-test".to_string(),
        task_id: "task-1".to_string(),
        platform: "desktop".to_string(),
        cwd: home.to_path_buf(),
        cancel_token: tokio_util::sync::CancellationToken::new(),
        is_subagent: false,
        is_background_review: false,
    };
    let tool_res = get_tool
        .execute(json!({ "task_id": created.id }), &ctx)
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&tool_res.content.as_text()).unwrap();
    assert_eq!(parsed["title"], "Ship Native Desktop");
    assert_eq!(parsed["status"], "in_progress");
    assert_eq!(parsed["priority"], "high");
    assert_eq!(parsed["comments"][0]["body"], "Looks great!");

    let sorted = list_tasks_sorted(home);
    assert_eq!(sorted.len(), 1);
}

#[test]
fn test_desktop_prefs_persistence_theme_and_last_profile() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HermesPaths::from_home(tmp.path().to_path_buf());

    let default_prefs = DesktopPrefs::load(paths.home());
    assert_eq!(default_prefs.theme, ThemeMode::Light);
    assert_eq!(default_prefs.last_profile, "default");

    let updated = DesktopPrefs {
        theme: ThemeMode::Dark,
        last_profile: "coding".to_string(),
        ..DesktopPrefs::default()
    };
    updated.save(paths.home()).unwrap();

    let reloaded = DesktopPrefs::load(paths.home());
    assert_eq!(reloaded.theme, ThemeMode::Dark);
    assert_eq!(reloaded.last_profile, "coding");
}

#[test]
fn test_markdown_and_wrap_handle_long_paragraphs_and_urls_without_panic() {
    let long_url = "https://example.com/very/long/path/segment/".repeat(8);
    let long_md = format!(
        "# Long Content Test\n\n\
         This is a very long paragraph with **bold words**, *italic notes*, `inline_code_identifier`, \
         and an unbroken URL {long_url} that must wrap cleanly without panicking or overflowing.\n\n\
         - Bullet with long URL: {long_url}\n\
         - Second bullet with multi-byte UTF-8: Halo dunia — café • → ←\n"
    );
    let blocks = parse_markdown(&long_md);
    assert!(
        blocks
            .iter()
            .any(|b| matches!(b, MarkdownBlock::Paragraph(_)))
    );
    assert!(
        blocks
            .iter()
            .any(|b| matches!(b, MarkdownBlock::BulletList(items) if items.len() == 2))
    );

    let wrapped = wrap_plain_text_lines(&long_md, 48);
    assert!(wrapped.len() > 8);
    for line in &wrapped {
        assert!(
            line.chars().count() <= 48,
            "wrapped line exceeded max width: {} chars",
            line.chars().count()
        );
    }
}

#[test]
fn test_windows_verbatim_unc_prefix_strip_and_file_uri_encoding() {
    let win_verbatim = std::path::Path::new(r"\\?\D:\lembara-studio\04 bahan\poster 01.png");
    let cleaned = strip_windows_verbatim_prefix(win_verbatim);
    assert_eq!(
        cleaned.to_string_lossy(),
        r"D:\lembara-studio\04 bahan\poster 01.png"
    );

    let uri = path_to_file_uri(win_verbatim);
    assert_eq!(uri, "file:///D:/lembara-studio/04%20bahan/poster%2001.png");
    assert!(!uri.contains("//?/"));
}

#[test]
fn test_extract_api_error_message_unwraps_json_error_field() {
    let json_err = br#"{"error":"invalid profile name"}"#;
    assert_eq!(extract_api_error_message(json_err), "invalid profile name");
    assert_eq!(extract_api_error_message(b"plain failure"), "plain failure");
    assert_eq!(extract_api_error_message(b""), "Unknown error");
}

#[tokio::test]
async fn test_create_profile_inherits_root_dotenv_and_backup_includes_kanban() {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use hermes_dashboard::{DashboardState, handle_dashboard_http_with_query};
    use hermes_memory::files::MemoryStore;
    use hermes_memory::sqlite::SessionDb;
    use hermes_types::config::BudgetConfig;
    use parking_lot::Mutex;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(root.join(".env"), "OPENAI_API_KEY=sk-test-inherited\n").unwrap();

    let db = Arc::new(SessionDb::open_in_memory().unwrap());
    let mem = Arc::new(Mutex::new(MemoryStore::new(
        root.join("memories"),
        2200,
        1375,
    )));
    let dash = DashboardState::new(db, BudgetConfig::default(), mem, root.join("skills"), None)
        .with_home_dir(root.to_path_buf());

    let create_body = json!({
        "name": "studio-test",
        "model": "gpt-4o-mini",
        "soul_md": "# Studio Persona"
    })
    .to_string();
    let resp = handle_dashboard_http_with_query(
        &dash,
        "POST",
        "/api/dashboard/profiles",
        &BTreeMap::new(),
        create_body.as_bytes(),
    )
    .await
    .unwrap();
    assert_eq!(resp.status, 201);

    // New profile must inherit root `.env` so API keys work immediately.
    let prof_dir = root.join("profiles").join("studio-test");
    let inherited_env = std::fs::read_to_string(prof_dir.join(".env")).unwrap();
    assert!(inherited_env.contains("OPENAI_API_KEY=sk-test-inherited"));

    // Create a kanban task in the profile and verify backup `.tar.gz` includes `kanban.json`
    // while strictly excluding `.env`.
    create_task(&prof_dir, "Backup Check", "", "todo", "medium", vec![]).unwrap();
    let mut q = BTreeMap::new();
    q.insert("profile".to_string(), "studio-test".to_string());
    let bak = handle_dashboard_http_with_query(&dash, "GET", "/api/dashboard/backup", &q, &[])
        .await
        .unwrap();
    assert_eq!(bak.status, 200);

    let gz = flate2::read::GzDecoder::new(bak.body.as_slice());
    let mut archive = tar::Archive::new(gz);
    let names: Vec<String> = archive
        .entries()
        .unwrap()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.path().ok().map(|p| p.to_string_lossy().to_string()))
        .collect();
    assert!(
        names.iter().any(|n| n == "kanban.json"),
        "backup must include kanban.json, got {names:?}"
    );
    assert!(
        names.iter().all(|n| !n.ends_with(".env")),
        "backup must never include .env"
    );
}

#[test]
fn test_markdown_heading_inline_code_and_proportional_table_widths() {
    let md = "## File tersimpan di `D:\\lembara-studio` dan **siap**";
    let blocks = parse_markdown(md);
    assert_eq!(blocks.len(), 1);
    let MarkdownBlock::Heading { level, text } = &blocks[0] else {
        panic!("expected Heading");
    };
    assert_eq!(*level, 2);
    let spans = parse_inline(text);
    assert!(spans.contains(&InlineSpan::Code(r"D:\lembara-studio".to_string())));
    assert!(spans.contains(&InlineSpan::Bold("siap".to_string())));

    let headers = vec![
        "Date".to_string(),
        "Status".to_string(),
        "Description".to_string(),
    ];
    let rows = vec![vec![
        "2026-12-31".to_string(),
        "Done".to_string(),
        "Carousel Instagram tentang sistem kerja AI agent yang rapi dan konsisten".to_string(),
    ]];
    let widths = compute_table_column_widths(&headers, &rows, 700.0);
    assert_eq!(widths.len(), 3);
    assert!(widths[0] >= 72.0 && widths[1] >= 72.0);
    assert!(
        widths[2] > widths[0] && widths[2] > widths[1],
        "description column must get proportionally more width: {widths:?}"
    );
}

#[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]
#[test]
fn test_toast_manager_deduplicates_identical_messages_within_3s() {
    use hermes_desktop::toast::ToastManager;

    let mut mgr = ToastManager::default();
    assert!(mgr.is_empty());

    mgr.push("Agent error: timeout", true);
    mgr.push("Agent error: timeout", true);
    assert_eq!(mgr.len(), 1, "identical error toast within 3s must dedup");

    mgr.push("Agent error: another error", true);
    assert_eq!(mgr.len(), 2, "distinct error toast must be appended");
}

#[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]
#[test]
fn test_app_icon_png_and_ico_assets_decode_cleanly() {
    let png_bytes = include_bytes!("../assets/app-icon.png");
    let png_img = image::load_from_memory(png_bytes).expect("app-icon.png must decode");
    assert_eq!(png_img.width(), 256);
    assert_eq!(png_img.height(), 256);

    let ico_bytes = include_bytes!("../assets/app-icon.ico");
    let ico_img = image::load_from_memory(ico_bytes).expect("app-icon.ico must decode");
    assert!(ico_img.width() > 0 && ico_img.height() > 0);
}

#[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]
#[test]
fn test_clipboard_rgba_to_png_attachment_roundtrip() {
    use hermes_desktop::clipboard::save_rgba_as_png_attachment;

    let tmp = tempfile::tempdir().unwrap();
    let w = 16u32;
    let h = 12u32;
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..(w * h) {
        rgba.extend_from_slice(&[0x2F, 0x6B, 0x56, 0xFF]);
    }

    let saved = save_rgba_as_png_attachment(tmp.path(), w, h, rgba).unwrap();
    assert!(saved.is_file());
    assert!(
        saved
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("clipboard_")
    );

    let decoded = image::open(&saved).unwrap().to_rgba8();
    assert_eq!(decoded.dimensions(), (w, h));
    assert_eq!(decoded.get_pixel(0, 0).0, [0x2F, 0x6B, 0x56, 0xFF]);
}

#[cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]
#[test]
fn test_theme_palettes_use_solid_alpha_255_and_table_cells_parse_inline_markdown() {
    use hermes_desktop::theme::ThemePalette;

    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        let p = ThemePalette::for_mode(mode);
        let colors = [
            p.bg,
            p.sidebar_bg,
            p.card,
            p.surface2,
            p.border,
            p.text,
            p.muted,
            p.accent,
            p.accent_fg,
            p.accent_soft,
            p.accent_text,
            p.user_bubble,
            p.code_bg,
            p.warn,
            p.warn_bg,
            p.danger,
            p.danger_bg,
        ];
        for c in colors {
            assert_eq!(
                c.a(),
                255,
                "theme {mode:?} color {c:?} must be solid (alpha 255, no premultiplied-alpha bug)"
            );
        }
    }

    let table_md = "| Status | Catatan |\n| --- | --- |\n| **wajib render di Chrome** | Error `statusCode 10221` |\n";
    let blocks = parse_markdown(table_md);
    let MarkdownBlock::Table { rows, .. } = &blocks[0] else {
        panic!("expected MarkdownBlock::Table");
    };
    let cell0 = parse_inline(&rows[0][0]);
    let cell1 = parse_inline(&rows[0][1]);
    assert!(cell0.contains(&InlineSpan::Bold("wajib render di Chrome".to_string())));
    assert!(cell1.contains(&InlineSpan::Code("statusCode 10221".to_string())));
}
