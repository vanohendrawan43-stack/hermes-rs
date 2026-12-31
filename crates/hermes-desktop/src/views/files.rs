//! Tab 3 — Sandboxed Workspace Files Explorer with native GPU image viewer, CSV table, and Markdown editor.

#![cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]

use std::path::Path;

use egui::{Align, Button, Frame, Layout, Margin, RichText, ScrollArea, Stroke, TextEdit};
use egui_extras::{Column, TableBuilder};

use crate::app::{HermesDesktopApp, NewFileModal};
use crate::backend::UiCommand;
use crate::files_core::{FileContentKind, format_size, parse_csv_rows};
use crate::markdown::render_markdown;

pub fn render_files(app: &mut HermesDesktopApp, ui: &mut egui::Ui) {
    let pal = app.palette;

    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Workspace Files")
                .size(19.0)
                .strong()
                .color(pal.text),
        );
        ui.label(
            RichText::new(format!("·  {}", app.workspace_dir.display()))
                .size(12.0)
                .color(pal.muted),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add(
                    Button::new(RichText::new("+ New File").strong().color(pal.accent_text))
                        .fill(pal.accent),
                )
                .clicked()
            {
                let prefix = if app.files_rel_dir.is_empty() {
                    String::new()
                } else {
                    format!("{}/", app.files_rel_dir)
                };
                app.new_file_modal = NewFileModal {
                    open: true,
                    rel_path: format!("{prefix}untitled.md"),
                    content: String::new(),
                };
            }
            if ui.button("Open Folder").clicked() {
                open_externally(&app.workspace_dir);
            }
            if ui.button("Refresh").clicked() {
                app.send_cmd(UiCommand::ListFiles(app.files_rel_dir.clone()));
            }
        });
    });
    ui.add_space(8.0);

    let avail_h = ui.available_height().max(260.0);
    let left_w = 280.0;

    ui.horizontal_top(|ui| {
        // Left column: breadcrumb + directory listing
        Frame::new()
            .fill(pal.card)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(12.0)
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(left_w);
                ui.set_min_height(avail_h - 12.0);

                ui.horizontal_wrapped(|ui| {
                    if ui.small_button("root").clicked() {
                        app.send_cmd(UiCommand::ListFiles(String::new()));
                    }
                    let mut acc = String::new();
                    for seg in app.files_rel_dir.split('/').filter(|s| !s.is_empty()) {
                        ui.label(RichText::new("/").color(pal.muted));
                        if !acc.is_empty() {
                            acc.push('/');
                        }
                        acc.push_str(seg);
                        let target = acc.clone();
                        if ui.small_button(seg).clicked() {
                            app.send_cmd(UiCommand::ListFiles(target));
                        }
                    }
                });
                ui.separator();

                let entries = app.files_entries.clone();
                let mut open_dir: Option<String> = None;
                let mut open_file: Option<String> = None;

                ScrollArea::vertical()
                    .id_salt("files_list_scroll")
                    .max_height((avail_h - 56.0).max(160.0))
                    .show(ui, |ui| {
                        for entry in &entries {
                            let icon = if entry.is_dir { "📁" } else { "📄" };
                            let label = if entry.is_dir {
                                format!("{icon} {}/", entry.name)
                            } else {
                                format!(
                                    "{icon} {}  ({})",
                                    entry.name,
                                    format_size(entry.size_bytes)
                                )
                            };
                            let is_selected = app
                                .opened_file
                                .as_ref()
                                .map(|f| f.rel_path == entry.rel_path)
                                .unwrap_or(false);
                            let fill = if is_selected {
                                pal.accent_soft
                            } else {
                                egui::Color32::TRANSPARENT
                            };
                            if ui
                                .add_sized(
                                    [ui.available_width(), 26.0],
                                    Button::new(RichText::new(label).size(12.5).color(pal.text))
                                        .fill(fill)
                                        .stroke(Stroke::NONE),
                                )
                                .clicked()
                            {
                                if entry.is_dir {
                                    open_dir = Some(entry.rel_path.clone());
                                } else {
                                    open_file = Some(entry.rel_path.clone());
                                }
                            }
                        }
                    });

                if let Some(dir) = open_dir {
                    app.send_cmd(UiCommand::ListFiles(dir));
                }
                if let Some(file) = open_file {
                    app.send_cmd(UiCommand::ReadFile(file));
                }
            });

        ui.add_space(10.0);

        // Right column: preview / editor
        Frame::new()
            .fill(pal.card)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(12.0)
            .inner_margin(Margin::same(14))
            .show(ui, |ui| {
                ui.set_width((ui.available_width() - 4.0).max(300.0));
                ui.set_min_height(avail_h - 12.0);

                let Some(file) = app.opened_file.clone() else {
                    ui.vertical_centered(|ui| {
                        ui.add_space(80.0);
                        ui.label(
                            RichText::new("Select a file to preview or edit")
                                .size(15.0)
                                .color(pal.muted),
                        );
                    });
                    return;
                };

                // File toolbar
                let abs_path = match &file.kind {
                    FileContentKind::Image { abs_path, .. }
                    | FileContentKind::Binary { abs_path, .. } => abs_path.clone(),
                    FileContentKind::Text(_) => app.workspace_dir.join(&file.rel_path),
                };
                let is_text = matches!(file.kind, FileContentKind::Text(_));
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(&file.rel_path)
                            .size(14.0)
                            .strong()
                            .color(pal.text),
                    );
                    ui.label(
                        RichText::new(format!("({})", format_size(file.size_bytes)))
                            .size(12.0)
                            .color(pal.muted),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Open Externally").clicked() {
                            open_externally(&abs_path);
                        }
                        if is_text {
                            if ui
                                .add(
                                    Button::new(RichText::new("Save").color(pal.accent_text))
                                        .fill(pal.accent),
                                )
                                .clicked()
                            {
                                app.send_cmd(UiCommand::WriteFile {
                                    rel_path: file.rel_path.clone(),
                                    content: app.file_editor_buf.clone(),
                                });
                            }
                            if file.ext == "md" || file.ext == "markdown" {
                                let lbl = if app.file_md_preview {
                                    "Edit"
                                } else {
                                    "Preview"
                                };
                                if ui.button(lbl).clicked() {
                                    app.file_md_preview = !app.file_md_preview;
                                }
                            }
                            if file.ext == "csv" {
                                let lbl = if app.file_csv_table_mode {
                                    "Raw Edit"
                                } else {
                                    "Table View"
                                };
                                if ui.button(lbl).clicked() {
                                    app.file_csv_table_mode = !app.file_csv_table_mode;
                                }
                            }
                        }
                    });
                });
                ui.separator();

                let body_h = (avail_h - 72.0).max(160.0);

                if let FileContentKind::Image {
                    abs_path: img_path, ..
                } = &file.kind
                {
                    let uri = path_to_file_uri(img_path);
                    ScrollArea::both().max_height(body_h).show(ui, |ui| {
                        ui.add(
                            egui::Image::from_uri(uri)
                                .max_width(ui.available_width() - 12.0)
                                .corner_radius(8.0),
                        );
                    });
                } else if let FileContentKind::Binary {
                    abs_path: bin_path, ..
                } = &file.kind
                {
                    ui.add_space(32.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(format!("Binary / External file (.{})", file.ext))
                                .size(15.0)
                                .strong()
                                .color(pal.text),
                        );
                        ui.label(
                            RichText::new(format!("Size: {}", format_size(file.size_bytes)))
                                .color(pal.muted),
                        );
                        ui.add_space(10.0);
                        if ui.button("Open Externally").clicked() {
                            open_externally(bin_path);
                        }
                    });
                } else if file.ext == "csv" && app.file_csv_table_mode {
                    let rows = parse_csv_rows(&app.file_editor_buf);
                    if rows.is_empty() {
                        ui.label(RichText::new("Empty CSV file").color(pal.muted));
                    } else {
                        let col_count = rows.iter().map(|r| r.len()).max().unwrap_or(1);
                        let mut tb = TableBuilder::new(ui)
                            .striped(true)
                            .max_scroll_height(body_h);
                        for _ in 0..col_count {
                            tb = tb.column(Column::auto().at_least(80.0).resizable(true));
                        }
                        tb.header(24.0, |mut header| {
                            if let Some(first) = rows.first() {
                                for c in 0..col_count {
                                    header.col(|ui| {
                                        let cell = first.get(c).map(String::as_str).unwrap_or("");
                                        ui.label(RichText::new(cell).strong().color(pal.text));
                                    });
                                }
                            }
                        })
                        .body(|mut body| {
                            for row in rows.iter().skip(1) {
                                body.row(22.0, |mut r| {
                                    for c in 0..col_count {
                                        r.col(|ui| {
                                            let cell = row.get(c).map(String::as_str).unwrap_or("");
                                            ui.label(RichText::new(cell).color(pal.text));
                                        });
                                    }
                                });
                            }
                        });
                    }
                } else if (file.ext == "md" || file.ext == "markdown") && app.file_md_preview {
                    ScrollArea::vertical().max_height(body_h).show(ui, |ui| {
                        render_markdown(ui, &app.file_editor_buf, &pal);
                    });
                } else {
                    ScrollArea::vertical().max_height(body_h).show(ui, |ui| {
                        ui.add(
                            TextEdit::multiline(&mut app.file_editor_buf)
                                .code_editor()
                                .desired_width(f32::INFINITY)
                                .desired_rows(26),
                        );
                    });
                }
            });
    });
}

pub fn render_new_file_modal(app: &mut HermesDesktopApp, ctx: &egui::Context) {
    if !app.new_file_modal.open {
        return;
    }
    let pal = app.palette;
    let mut open = true;
    egui::Window::new("Create Workspace File")
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .fixed_size(egui::vec2(460.0, 320.0))
        .show(ctx, |ui| {
            ui.label("Relative Path (e.g. notes/plan.md)");
            ui.text_edit_singleline(&mut app.new_file_modal.rel_path);
            ui.add_space(6.0);
            ui.label("Initial Content");
            ui.add(
                TextEdit::multiline(&mut app.new_file_modal.content)
                    .code_editor()
                    .desired_rows(8)
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    app.new_file_modal.open = false;
                }
                if ui
                    .add(
                        Button::new(RichText::new("Create & Save").color(pal.accent_text))
                            .fill(pal.accent),
                    )
                    .clicked()
                {
                    let rel = app.new_file_modal.rel_path.trim().to_string();
                    if !rel.is_empty() {
                        app.send_cmd(UiCommand::WriteFile {
                            rel_path: rel,
                            content: app.new_file_modal.content.clone(),
                        });
                        app.new_file_modal = NewFileModal::default();
                    }
                }
            });
        });
    if !open {
        app.new_file_modal.open = false;
    }
}

fn path_to_file_uri(path: &Path) -> String {
    let norm = path.to_string_lossy().replace('\\', "/");
    if norm.starts_with('/') {
        format!("file://{norm}")
    } else {
        format!("file:///{norm}")
    }
}

fn open_externally(path: &Path) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer").arg(path).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(path).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
}
