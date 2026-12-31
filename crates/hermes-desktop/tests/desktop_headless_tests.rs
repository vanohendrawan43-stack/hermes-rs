#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use hermes_desktop::files_core::{
    FileContentKind, is_sensitive_path, list_workspace_dir, read_workspace_file,
    write_workspace_file,
};
use hermes_desktop::kanban_core::{add_comment, create_task, list_tasks_sorted, update_task};
use hermes_desktop::markdown::{MarkdownBlock, parse_markdown, wrap_plain_text_lines};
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
