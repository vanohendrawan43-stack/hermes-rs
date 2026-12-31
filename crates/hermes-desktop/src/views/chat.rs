//! Tab 1 — Streaming AI Chat with Markdown rendering, `<think>` toggle, tool pills, and `rfd` attachments.

#![cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]

use egui::{
    Align, Button, CollapsingHeader, Frame, Key, Label, Layout, Margin, RichText, ScrollArea,
    Stroke, TextEdit,
};

use crate::app::{ChatMessageUi, HermesDesktopApp};
use crate::backend::UiCommand;
use crate::clipboard::{is_ctrl_down_windows, is_ctrl_v_down_windows};
use crate::files_core::path_to_file_uri;
use crate::markdown::render_markdown;

const STARTER_PROMPTS: &[&str] = &[
    "Review my Kanban board and suggest the top 3 priorities for today.",
    "Inspect the current workspace files and summarize the project structure.",
    "Check my active MCP servers, budget usage, and system health.",
];

pub fn render_chat(app: &mut HermesDesktopApp, ui: &mut egui::Ui) {
    let pal = app.palette;
    let panel_w = ui.available_width().max(320.0);
    ui.set_max_width(panel_w);

    // 3-path Ctrl+V clipboard image/file paste detection (bypasses egui-winit 0.31 swallowing
    // Key::V press when the clipboard contains an image instead of text).
    let win_focused = ui.input(|i| i.focused);
    let curr_ctrl_v_down = if win_focused {
        is_ctrl_v_down_windows()
    } else {
        false
    };
    let rising_edge_win32 = win_focused && !app.prev_ctrl_v_down && curr_ctrl_v_down;
    app.prev_ctrl_v_down = curr_ctrl_v_down;

    if win_focused {
        let (had_text_paste, key_press_paste, key_release_paste) = ui.input(|i| {
            let had_text = i
                .events
                .iter()
                .any(|e| matches!(e, egui::Event::Paste(s) if !s.is_empty()));
            let press = i.modifiers.command && i.key_pressed(Key::V);
            let release = i.events.iter().any(|e| {
                matches!(
                    e,
                    egui::Event::Key {
                        key: Key::V,
                        pressed: false,
                        modifiers,
                        ..
                    } if modifiers.command || is_ctrl_down_windows()
                )
            });
            (had_text, press, release)
        });
        let cooldown_ok = app
            .last_clipboard_paste_at
            .is_none_or(|t| t.elapsed() >= std::time::Duration::from_millis(300));
        if !had_text_paste
            && cooldown_ok
            && (rising_edge_win32 || key_press_paste || key_release_paste)
        {
            app.try_paste_clipboard_attachment(false);
        }
    }

    // Header
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Workspace Chat")
                .size(19.0)
                .strong()
                .color(pal.text),
        );
        ui.label(
            RichText::new(format!("·  {}", app.active_profile))
                .size(13.0)
                .color(pal.muted),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if app.is_streaming
                && ui
                    .add(
                        Button::new(RichText::new("Stop").strong().color(pal.danger))
                            .fill(pal.danger_bg),
                    )
                    .clicked()
            {
                app.send_cmd(UiCommand::StopTurn);
            }
        });
    });
    ui.add_space(6.0);

    // Reserve composer height at bottom
    let mut composer_reserve = if app.pending_attachments.is_empty() {
        118.0
    } else {
        148.0
    };
    if app.last_chat_error.is_some() {
        composer_reserve += 58.0;
    }
    let scroll_h = (ui.available_height() - composer_reserve).max(160.0);

    let mut starter_clicked: Option<String> = None;

    ScrollArea::vertical()
        .id_salt("chat_messages_scroll")
        .max_height(scroll_h)
        .max_width(panel_w)
        .auto_shrink([false, false])
        .stick_to_bottom(true)
        .show(ui, |ui| {
            ui.set_max_width(panel_w);
            ui.set_width((panel_w - 8.0).max(280.0));
            if app.messages.is_empty() {
                ui.add_space(32.0);
                ui.vertical_centered(|ui| {
                    ui.add(
                        egui::Image::from_bytes(
                            "bytes://app-icon.png",
                            include_bytes!("../../assets/app-icon.png"),
                        )
                        .fit_to_exact_size(egui::vec2(56.0, 56.0))
                        .corner_radius(14.0),
                    );
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("Welcome to Hermes Workspace")
                            .size(22.0)
                            .strong()
                            .color(pal.text),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "Your personal AI workspace — local tools, memory, Kanban, and skills.",
                        )
                        .size(13.5)
                        .color(pal.muted),
                    );
                    ui.add_space(20.0);
                    for prompt in STARTER_PROMPTS {
                        if ui
                            .add_sized(
                                [540.0_f32.min(ui.available_width() - 24.0), 40.0],
                                Button::new(RichText::new(*prompt).size(13.0).color(pal.text))
                                    .fill(pal.card)
                                    .stroke(Stroke::new(1.0_f32, pal.border)),
                            )
                            .clicked()
                        {
                            starter_clicked = Some((*prompt).to_string());
                        }
                        ui.add_space(6.0);
                    }
                });
            } else {
                for (idx, msg) in app.messages.iter().enumerate() {
                    if msg.role == "user" {
                        let user_max_w = (panel_w * 0.72).max(220.0);
                        ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                            Frame::new()
                                .fill(pal.user_bubble)
                                .stroke(Stroke::new(1.0_f32, pal.border))
                                .corner_radius(14.0)
                                .inner_margin(Margin::symmetric(14, 10))
                                .show(ui, |ui| {
                                    ui.set_max_width(user_max_w);
                                    ui.with_layout(Layout::top_down(Align::LEFT), |ui| {
                                        ui.add(
                                            Label::new(
                                                RichText::new(&msg.content)
                                                    .size(14.0)
                                                    .color(pal.text),
                                            )
                                            .wrap()
                                            .selectable(true),
                                        );
                                    });
                                });
                        });
                    } else {
                        // Assistant open layout with locked width
                        let asst_w = (panel_w - 36.0).max(240.0);
                        Frame::new()
                            .fill(pal.card)
                            .stroke(Stroke::new(1.0_f32, pal.border))
                            .corner_radius(14.0)
                            .inner_margin(Margin::symmetric(16, 12))
                            .show(ui, |ui| {
                                ui.set_max_width(asst_w);
                                ui.set_width(asst_w);
                                ui.label(
                                    RichText::new("Hermes")
                                        .size(11.5)
                                        .strong()
                                        .color(pal.accent_fg),
                                );

                                if !msg.reasoning.trim().is_empty() {
                                    ui.add_space(4.0);
                                    CollapsingHeader::new(
                                        RichText::new("Thought process")
                                            .size(12.0)
                                            .color(pal.muted),
                                    )
                                    .id_salt(("thought", idx))
                                    .default_open(false)
                                    .show(ui, |ui| {
                                        Frame::new()
                                            .fill(pal.surface2)
                                            .corner_radius(8.0)
                                            .inner_margin(8)
                                            .show(ui, |ui| {
                                                ui.add(
                                                    Label::new(
                                                        RichText::new(&msg.reasoning)
                                                            .size(12.0)
                                                            .italics()
                                                            .color(pal.muted),
                                                    )
                                                    .wrap()
                                                    .selectable(true),
                                                );
                                            });
                                    });
                                }

                                if !msg.tools.is_empty() {
                                    ui.add_space(4.0);
                                    let render_pills = |ui: &mut egui::Ui| {
                                        ui.horizontal_wrapped(|ui| {
                                            for pill in &msg.tools {
                                                let (bg, fg) = match pill.status.as_str() {
                                                    "running" => (pal.warn_bg, pal.warn),
                                                    "err" => (pal.danger_bg, pal.danger),
                                                    _ => (pal.accent_soft, pal.accent_fg),
                                                };
                                                let text = match pill.latency_ms {
                                                    Some(ms) => {
                                                        format!(
                                                            "{} · {} ({}ms)",
                                                            pill.name, pill.status, ms
                                                        )
                                                    }
                                                    None => {
                                                        format!("{} · {}", pill.name, pill.status)
                                                    }
                                                };
                                                ui.add(
                                                    Button::new(
                                                        RichText::new(text)
                                                            .size(11.5)
                                                            .strong()
                                                            .color(fg),
                                                    )
                                                    .fill(bg)
                                                    .stroke(Stroke::NONE)
                                                    .corner_radius(8.0)
                                                    .wrap_mode(egui::TextWrapMode::Extend)
                                                    .sense(egui::Sense::hover()),
                                                );
                                            }
                                        });
                                    };

                                    if msg.tools.len() > 6 {
                                        let ok_cnt =
                                            msg.tools.iter().filter(|p| p.status == "ok").count();
                                        let err_cnt =
                                            msg.tools.iter().filter(|p| p.status == "err").count();
                                        let run_cnt = msg
                                            .tools
                                            .iter()
                                            .filter(|p| p.status == "running")
                                            .count();
                                        let summary = if run_cnt > 0 {
                                            format!(
                                                "Tools ({} · {} ok, {} err, {} running)",
                                                msg.tools.len(),
                                                ok_cnt,
                                                err_cnt,
                                                run_cnt
                                            )
                                        } else {
                                            format!(
                                                "Tools ({} · {} ok, {} err)",
                                                msg.tools.len(),
                                                ok_cnt,
                                                err_cnt
                                            )
                                        };
                                        let is_active_stream =
                                            app.is_streaming && idx + 1 == app.messages.len();
                                        CollapsingHeader::new(
                                            RichText::new(summary).size(12.0).color(pal.muted),
                                        )
                                        .id_salt(("tools_collapse", idx))
                                        .default_open(is_active_stream)
                                        .show(ui, render_pills);
                                    } else {
                                        render_pills(ui);
                                    }
                                }

                                ui.add_space(4.0);
                                if !msg.content.is_empty() {
                                    render_markdown(ui, &msg.content, &pal);
                                } else if app.is_streaming && idx + 1 == app.messages.len() {
                                    ui.label(
                                        RichText::new("Thinking...").italics().color(pal.muted),
                                    );
                                }
                            });
                    }
                    ui.add_space(10.0);
                }
            }
            if app.scroll_chat_to_bottom {
                ui.scroll_to_cursor(Some(Align::BOTTOM));
                app.scroll_chat_to_bottom = false;
            }
        });

    ui.add_space(8.0);

    // Persistent Error Banner (DESK-07) locked to panel_w so long errors wrap cleanly and
    // Copy Error / × buttons always stay fully visible.
    if let Some(err_text) = app.last_chat_error.clone() {
        let banner_w = (panel_w - 16.0).max(260.0);
        let text_w = (banner_w - 150.0).max(160.0);
        Frame::new()
            .fill(pal.danger_bg)
            .stroke(Stroke::new(1.0_f32, pal.danger))
            .corner_radius(10.0)
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_max_width(banner_w);
                ui.set_width(banner_w);
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.set_max_width(text_w);
                        ui.set_width(text_w);
                        ui.add(
                            Label::new(RichText::new(&err_text).size(12.5).color(pal.danger))
                                .wrap()
                                .selectable(true),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                        if ui.small_button("×").on_hover_text("Dismiss").clicked() {
                            app.last_chat_error = None;
                        }
                        if ui.small_button("Copy Error").clicked() {
                            ui.ctx().copy_text(err_text.clone());
                        }
                    });
                });
            });
        ui.add_space(6.0);
    }

    // Attachment chips (with 36x36 rounded thumbnail preview for images)
    if !app.pending_attachments.is_empty() {
        let mut remove_idx: Option<usize> = None;
        ui.horizontal_wrapped(|ui| {
            for (i, att) in app.pending_attachments.iter().enumerate() {
                Frame::new()
                    .fill(pal.surface2)
                    .stroke(Stroke::new(1.0_f32, pal.border))
                    .corner_radius(8.0)
                    .inner_margin(Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if att.is_image {
                                let uri = path_to_file_uri(&att.path);
                                ui.add(
                                    egui::Image::from_uri(uri)
                                        .fit_to_exact_size(egui::vec2(36.0, 36.0))
                                        .corner_radius(6.0),
                                );
                                ui.label(RichText::new(&att.name).size(12.0).color(pal.text));
                            } else {
                                ui.label(
                                    RichText::new(format!("[file] {}", att.name))
                                        .size(12.0)
                                        .color(pal.text),
                                );
                            }
                            if ui.small_button("×").clicked() {
                                remove_idx = Some(i);
                            }
                        });
                    });
            }
        });
        if let Some(i) = remove_idx {
            app.pending_attachments.remove(i);
        }
        ui.add_space(4.0);
    }

    // Composer Card (locked to panel_w so Send/Stop never clip off-screen)
    let mut trigger_send = false;
    Frame::new()
        .fill(pal.card)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(14.0)
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_max_width((panel_w - 24.0).max(280.0));
            ui.set_width((panel_w - 24.0).max(280.0));
            // Consume plain Enter BEFORE TextEdit when composer had focus so mid-line Enter
            // never inserts a stray newline before sending (DESK-16).
            if app.composer_had_focus
                && !app.is_streaming
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter))
            {
                trigger_send = true;
            }
            let resp = ui.add(
                TextEdit::multiline(&mut app.chat_input)
                    .hint_text("Message Hermes... (Enter to send, Shift+Enter for newline)")
                    .desired_rows(2)
                    .desired_width(f32::INFINITY)
                    .frame(false),
            );
            app.composer_had_focus = resp.has_focus();

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui
                    .button("Attach File / Image")
                    .on_hover_text("Attach image or text document via native file picker (or drag-and-drop / Ctrl+V)")
                    .clicked()
                    && let Some(paths) = rfd::FileDialog::new().pick_files()
                {
                    for path in paths {
                        app.attach_path(path);
                    }
                }
                if ui
                    .button("Paste Image")
                    .on_hover_text("Paste screenshot or copied image/file from clipboard (Ctrl+V)")
                    .clicked()
                {
                    app.try_paste_clipboard_attachment(true);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if app.is_streaming {
                        if ui
                            .add(
                                Button::new(RichText::new("Stop").strong().color(pal.danger))
                                    .fill(pal.danger_bg),
                            )
                            .clicked()
                        {
                            app.send_cmd(UiCommand::StopTurn);
                        }
                    } else if ui
                        .add(
                            Button::new(RichText::new("Send").strong().color(pal.accent_text))
                                .fill(pal.accent),
                        )
                        .clicked()
                    {
                        trigger_send = true;
                    }
                });
            });
        });

    if let Some(prompt) = starter_clicked {
        app.chat_input = prompt;
        trigger_send = true;
    }

    if trigger_send && !app.is_streaming {
        let text = app.chat_input.trim().to_string();
        if !text.is_empty() || !app.pending_attachments.is_empty() {
            let attachments = std::mem::take(&mut app.pending_attachments);
            let display_text = if attachments.is_empty() {
                text.clone()
            } else {
                let names: Vec<String> = attachments.iter().map(|a| a.name.clone()).collect();
                format!("{text}\n[Attached: {}]", names.join(", "))
            };
            app.messages.push(ChatMessageUi {
                role: "user".to_string(),
                content: display_text,
                reasoning: String::new(),
                tools: Vec::new(),
            });
            app.chat_input.clear();
            app.last_chat_error = None;
            app.is_streaming = true;
            app.scroll_chat_to_bottom = true;
            app.send_cmd(UiCommand::SendMessage { text, attachments });
        }
    }
}
