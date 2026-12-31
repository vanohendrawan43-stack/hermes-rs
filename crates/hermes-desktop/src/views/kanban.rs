//! Tab 2 — Visual 5-Column Kanban Board synced 2-way with `kanban.json` (`kanban_*` tools).

#![cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]

use egui::{
    Align, Button, ComboBox, Frame, Id, Layout, Margin, RichText, ScrollArea, Stroke, TextEdit,
};

use crate::app::{HermesDesktopApp, NewTaskModal, TaskDetailModal};
use crate::backend::UiCommand;
use crate::kanban_core::{KANBAN_COLUMNS, KanbanTask};

const KANBAN_STATUSES: &[&str] = &["todo", "in_progress", "review", "blocked", "done"];
const KANBAN_PRIORITIES: &[&str] = &["low", "medium", "high", "urgent"];

pub fn render_kanban(app: &mut HermesDesktopApp, ui: &mut egui::Ui) {
    let pal = app.palette;

    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Kanban Board")
                .size(19.0)
                .strong()
                .color(pal.text),
        );
        ui.label(
            RichText::new(format!(
                "·  {} tasks (synced with kanban_* tools)",
                app.kanban_tasks.len()
            ))
            .size(12.5)
            .color(pal.muted),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add(
                    Button::new(RichText::new("+ New Task").strong().color(pal.accent_text))
                        .fill(pal.accent),
                )
                .clicked()
            {
                app.new_task_modal = NewTaskModal {
                    open: true,
                    ..Default::default()
                };
            }
            if ui.button("Refresh").clicked() {
                app.send_cmd(UiCommand::RefreshKanban);
            }
        });
    });
    ui.add_space(10.0);

    let mut pending_move: Option<(String, String)> = None;
    let mut open_detail: Option<KanbanTask> = None;

    ScrollArea::horizontal()
        .id_salt("kanban_columns_hscroll")
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                let col_w = 248.0;
                let col_h = (ui.available_height() - 12.0).max(320.0);

                for (col_idx, (status_key, col_title)) in KANBAN_COLUMNS.iter().enumerate() {
                    let col_tasks: Vec<KanbanTask> = app
                        .kanban_tasks
                        .iter()
                        .filter(|t| t.status == *status_key)
                        .cloned()
                        .collect();

                    let drop_frame = Frame::new()
                        .fill(pal.surface2)
                        .stroke(Stroke::new(1.0_f32, pal.border))
                        .corner_radius(12.0)
                        .inner_margin(Margin::same(10));

                    let (_, dropped_payload) = ui.dnd_drop_zone::<String, ()>(drop_frame, |ui| {
                        ui.set_width(col_w);
                        ui.set_min_height(col_h);

                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(*col_title)
                                    .size(14.0)
                                    .strong()
                                    .color(pal.text),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format!("{}", col_tasks.len()))
                                        .size(12.0)
                                        .color(pal.muted),
                                );
                            });
                        });
                        ui.add_space(6.0);

                        ScrollArea::vertical()
                            .id_salt(("kanban_col", *status_key))
                            .max_height((col_h - 36.0).max(120.0))
                            .show(ui, |ui| {
                                for task in &col_tasks {
                                    let card_id = Id::new(("kanban_task_drag", &task.id));
                                    ui.dnd_drag_source(card_id, task.id.clone(), |ui| {
                                        Frame::new()
                                            .fill(pal.card)
                                            .stroke(Stroke::new(1.0_f32, pal.border))
                                            .corner_radius(10.0)
                                            .inner_margin(Margin::same(10))
                                            .show(ui, |ui| {
                                                ui.set_width(col_w - 22.0);
                                                ui.horizontal(|ui| {
                                                    let (p_bg, p_fg) =
                                                        priority_colors(&task.priority, &pal);
                                                    Frame::new()
                                                        .fill(p_bg)
                                                        .corner_radius(6.0)
                                                        .inner_margin(Margin::symmetric(6, 2))
                                                        .show(ui, |ui| {
                                                            ui.label(
                                                                RichText::new(
                                                                    task.priority.to_uppercase(),
                                                                )
                                                                .size(10.0)
                                                                .strong()
                                                                .color(p_fg),
                                                            );
                                                        });
                                                    ui.label(
                                                        RichText::new(&task.id)
                                                            .size(10.5)
                                                            .monospace()
                                                            .color(pal.muted),
                                                    );
                                                });
                                                ui.add_space(4.0);
                                                if ui
                                                    .add(
                                                        Button::new(
                                                            RichText::new(&task.title)
                                                                .size(13.0)
                                                                .strong()
                                                                .color(pal.text),
                                                        )
                                                        .fill(egui::Color32::TRANSPARENT)
                                                        .stroke(Stroke::NONE),
                                                    )
                                                    .clicked()
                                                {
                                                    open_detail = Some(task.clone());
                                                }
                                                if !task.labels.is_empty() {
                                                    ui.horizontal_wrapped(|ui| {
                                                        for lbl in &task.labels {
                                                            ui.add(
                                                                Button::new(
                                                                    RichText::new(lbl)
                                                                        .size(10.5)
                                                                        .color(pal.accent_fg),
                                                                )
                                                                .fill(pal.accent_soft)
                                                                .stroke(Stroke::NONE)
                                                                .corner_radius(6.0)
                                                                .wrap_mode(
                                                                    egui::TextWrapMode::Extend,
                                                                )
                                                                .sense(egui::Sense::hover()),
                                                            );
                                                        }
                                                    });
                                                }
                                                ui.add_space(4.0);
                                                ui.horizontal(|ui| {
                                                    if col_idx > 0
                                                        && ui
                                                            .small_button("←")
                                                            .on_hover_text("Move left")
                                                            .clicked()
                                                    {
                                                        pending_move = Some((
                                                            task.id.clone(),
                                                            KANBAN_COLUMNS[col_idx - 1]
                                                                .0
                                                                .to_string(),
                                                        ));
                                                    }
                                                    if col_idx + 1 < KANBAN_COLUMNS.len()
                                                        && ui
                                                            .small_button("→")
                                                            .on_hover_text("Move right")
                                                            .clicked()
                                                    {
                                                        pending_move = Some((
                                                            task.id.clone(),
                                                            KANBAN_COLUMNS[col_idx + 1]
                                                                .0
                                                                .to_string(),
                                                        ));
                                                    }
                                                    ui.with_layout(
                                                        Layout::right_to_left(Align::Center),
                                                        |ui| {
                                                            if !task.comments.is_empty() {
                                                                ui.label(
                                                                    RichText::new(format!(
                                                                        "{} cmt",
                                                                        task.comments.len()
                                                                    ))
                                                                    .size(10.5)
                                                                    .color(pal.muted),
                                                                );
                                                            }
                                                        },
                                                    );
                                                });
                                            });
                                    });
                                    ui.add_space(6.0);
                                }
                            });
                    });

                    if let Some(dragged_id) = dropped_payload {
                        let already_here = app
                            .kanban_tasks
                            .iter()
                            .any(|t| t.id == *dragged_id && t.status == *status_key);
                        if !already_here {
                            pending_move = Some(((*dragged_id).clone(), (*status_key).to_string()));
                        }
                    }
                    ui.add_space(10.0);
                }
            });
        });

    if let Some((id, new_status)) = pending_move {
        app.send_cmd(UiCommand::KanbanUpdate {
            id,
            title: None,
            description: None,
            status: Some(new_status),
            priority: None,
            labels: None,
        });
    }

    if let Some(task) = open_detail {
        app.task_detail_modal = TaskDetailModal {
            task_id: Some(task.id),
            title: task.title,
            description: task.description,
            status: task.status,
            priority: task.priority,
            labels: task.labels.join(", "),
            comment_draft: String::new(),
        };
    }
}

pub fn render_kanban_modals(app: &mut HermesDesktopApp, ctx: &egui::Context) {
    let pal = app.palette;

    // New Task Modal
    if app.new_task_modal.open {
        let mut open = true;
        egui::Window::new("New Kanban Task")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .fixed_size(egui::vec2(440.0, 340.0))
            .show(ctx, |ui| {
                ui.label("Title");
                ui.text_edit_singleline(&mut app.new_task_modal.title);
                ui.add_space(6.0);
                ui.label("Description");
                ui.add(
                    TextEdit::multiline(&mut app.new_task_modal.description)
                        .desired_rows(4)
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Status:");
                    ComboBox::from_id_salt("new_task_status")
                        .selected_text(&app.new_task_modal.status)
                        .show_ui(ui, |ui| {
                            for s in KANBAN_STATUSES {
                                ui.selectable_value(
                                    &mut app.new_task_modal.status,
                                    (*s).to_string(),
                                    *s,
                                );
                            }
                        });
                    ui.label("Priority:");
                    ComboBox::from_id_salt("new_task_priority")
                        .selected_text(&app.new_task_modal.priority)
                        .show_ui(ui, |ui| {
                            for p in KANBAN_PRIORITIES {
                                ui.selectable_value(
                                    &mut app.new_task_modal.priority,
                                    (*p).to_string(),
                                    *p,
                                );
                            }
                        });
                });
                ui.add_space(6.0);
                ui.label("Labels (comma-separated)");
                ui.text_edit_singleline(&mut app.new_task_modal.labels);
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        app.new_task_modal.open = false;
                    }
                    if ui
                        .add(
                            Button::new(RichText::new("Create").color(pal.accent_text))
                                .fill(pal.accent),
                        )
                        .clicked()
                    {
                        let title = app.new_task_modal.title.trim().to_string();
                        if !title.is_empty() {
                            let labels = app
                                .new_task_modal
                                .labels
                                .split(',')
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect();
                            app.send_cmd(UiCommand::KanbanCreate {
                                title,
                                description: app.new_task_modal.description.clone(),
                                status: app.new_task_modal.status.clone(),
                                priority: app.new_task_modal.priority.clone(),
                                labels,
                            });
                            app.new_task_modal = NewTaskModal::default();
                        }
                    }
                });
            });
        if !open {
            app.new_task_modal.open = false;
        }
    }

    // Task Detail Modal
    if let Some(task_id) = app.task_detail_modal.task_id.clone() {
        let mut open = true;
        let comments = app
            .kanban_tasks
            .iter()
            .find(|t| t.id == task_id)
            .map(|t| t.comments.clone())
            .unwrap_or_default();

        egui::Window::new(format!("Task {task_id}"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_size(egui::vec2(500.0, 460.0))
            .show(ctx, |ui| {
                ScrollArea::vertical().show(ui, |ui| {
                    ui.label("Title");
                    ui.text_edit_singleline(&mut app.task_detail_modal.title);
                    ui.add_space(6.0);
                    ui.label("Description");
                    ui.add(
                        TextEdit::multiline(&mut app.task_detail_modal.description)
                            .desired_rows(4)
                            .desired_width(f32::INFINITY),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label("Status:");
                        ComboBox::from_id_salt("detail_task_status")
                            .selected_text(&app.task_detail_modal.status)
                            .show_ui(ui, |ui| {
                                for s in KANBAN_STATUSES {
                                    ui.selectable_value(
                                        &mut app.task_detail_modal.status,
                                        (*s).to_string(),
                                        *s,
                                    );
                                }
                            });
                        ui.label("Priority:");
                        ComboBox::from_id_salt("detail_task_priority")
                            .selected_text(&app.task_detail_modal.priority)
                            .show_ui(ui, |ui| {
                                for p in KANBAN_PRIORITIES {
                                    ui.selectable_value(
                                        &mut app.task_detail_modal.priority,
                                        (*p).to_string(),
                                        *p,
                                    );
                                }
                            });
                    });
                    ui.add_space(6.0);
                    ui.label("Labels (comma-separated)");
                    ui.text_edit_singleline(&mut app.task_detail_modal.labels);
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add(
                                Button::new(RichText::new("Save Changes").color(pal.accent_text))
                                    .fill(pal.accent),
                            )
                            .clicked()
                        {
                            let labels = app
                                .task_detail_modal
                                .labels
                                .split(',')
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect();
                            app.send_cmd(UiCommand::KanbanUpdate {
                                id: task_id.clone(),
                                title: Some(app.task_detail_modal.title.clone()),
                                description: Some(app.task_detail_modal.description.clone()),
                                status: Some(app.task_detail_modal.status.clone()),
                                priority: Some(app.task_detail_modal.priority.clone()),
                                labels: Some(labels),
                            });
                        }
                        if ui
                            .add(
                                Button::new(RichText::new("Delete Task").color(pal.danger))
                                    .fill(pal.danger_bg),
                            )
                            .clicked()
                        {
                            app.send_cmd(UiCommand::KanbanDelete(task_id.clone()));
                            app.task_detail_modal.task_id = None;
                        }
                    });

                    ui.separator();
                    ui.label(
                        RichText::new(format!("Comments ({})", comments.len()))
                            .strong()
                            .color(pal.text),
                    );
                    for c in &comments {
                        Frame::new()
                            .fill(pal.surface2)
                            .corner_radius(8.0)
                            .inner_margin(8)
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new(format!("{} · {}", c.author, c.created_at))
                                        .size(11.0)
                                        .color(pal.muted),
                                );
                                ui.label(RichText::new(&c.body).size(12.5).color(pal.text));
                            });
                        ui.add_space(4.0);
                    }
                    ui.horizontal(|ui| {
                        ui.add(
                            TextEdit::singleline(&mut app.task_detail_modal.comment_draft)
                                .hint_text("Add comment...")
                                .desired_width(ui.available_width() - 80.0),
                        );
                        if ui.button("Post").clicked() {
                            let body = app.task_detail_modal.comment_draft.trim().to_string();
                            if !body.is_empty() {
                                app.send_cmd(UiCommand::KanbanComment {
                                    id: task_id.clone(),
                                    body,
                                });
                                app.task_detail_modal.comment_draft.clear();
                            }
                        }
                    });
                });
            });
        if !open {
            app.task_detail_modal.task_id = None;
        }
    }
}

fn priority_colors(
    priority: &str,
    pal: &crate::theme::ThemePalette,
) -> (egui::Color32, egui::Color32) {
    match priority {
        "urgent" | "high" => (pal.danger_bg, pal.danger),
        "medium" => (pal.warn_bg, pal.warn),
        _ => (pal.accent_soft, pal.accent_fg),
    }
}
