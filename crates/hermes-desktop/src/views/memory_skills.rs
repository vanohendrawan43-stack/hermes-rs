//! Tab 4 (Memory & Persona: `SOUL.md`, `MEMORY.md`, `USER.md`) & Tab 5 (Skills Manager).

#![cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]

use egui::{Align, Button, Frame, Layout, Margin, RichText, ScrollArea, Stroke, TextEdit};

use crate::app::{HermesDesktopApp, MemorySubTab};
use crate::backend::UiCommand;

pub fn render_memory(app: &mut HermesDesktopApp, ui: &mut egui::Ui) {
    let pal = app.palette;

    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Memory & Persona")
                .size(19.0)
                .strong()
                .color(pal.text),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Reload").clicked() {
                app.send_cmd(UiCommand::LoadMemory);
            }
        });
    });
    ui.add_space(8.0);

    ui.horizontal(|ui| {
        for (sub, label) in [
            (MemorySubTab::Soul, "SOUL.md (Persona)"),
            (MemorySubTab::Memory, "MEMORY.md (2,200 chars)"),
            (MemorySubTab::User, "USER.md (1,375 chars)"),
        ] {
            let active = app.memory_subtab == sub;
            let fill = if active { pal.accent } else { pal.surface2 };
            let fg = if active { pal.accent_text } else { pal.text };
            if ui
                .add(Button::new(RichText::new(label).color(fg)).fill(fill))
                .clicked()
            {
                app.memory_subtab = sub;
            }
        }
    });
    ui.add_space(8.0);

    let (target, limit_opt, buf) = match app.memory_subtab {
        MemorySubTab::Soul => ("soul", None, &mut app.soul_buf),
        MemorySubTab::Memory => ("memory", Some(2200usize), &mut app.memory_buf),
        MemorySubTab::User => ("user", Some(1375usize), &mut app.user_buf),
    };

    let char_count = buf.chars().count();
    let mut trigger_save = false;

    Frame::new()
        .fill(pal.card)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(12.0)
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(limit) = limit_opt {
                    let col = if char_count > limit {
                        pal.danger
                    } else {
                        pal.muted
                    };
                    ui.label(
                        RichText::new(format!("{char_count} / {limit} characters"))
                            .size(12.5)
                            .color(col),
                    );
                } else {
                    ui.label(
                        RichText::new(format!("{char_count} characters"))
                            .size(12.5)
                            .color(pal.muted),
                    );
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            Button::new(RichText::new("Save").strong().color(pal.accent_text))
                                .fill(pal.accent),
                        )
                        .clicked()
                    {
                        trigger_save = true;
                    }
                });
            });
            ui.add_space(6.0);

            if matches!(app.memory_subtab, MemorySubTab::Memory | MemorySubTab::User) {
                ui.horizontal(|ui| {
                    ui.add(
                        TextEdit::singleline(&mut app.memory_new_entry)
                            .hint_text("Quick append entry (separated by § delimiter)...")
                            .desired_width((ui.available_width() - 110.0).max(180.0)),
                    );
                    if ui.button("+ Add Entry").clicked() {
                        let entry = app.memory_new_entry.trim().to_string();
                        if !entry.is_empty() {
                            if !buf.trim().is_empty() {
                                buf.push_str("\n§\n");
                            }
                            buf.push_str(&entry);
                            app.memory_new_entry.clear();
                            trigger_save = true;
                        }
                    }
                });
                ui.add_space(6.0);
            }

            let h = (ui.available_height() - 18.0).max(220.0);
            ScrollArea::vertical().max_height(h).show(ui, |ui| {
                ui.add(
                    TextEdit::multiline(buf)
                        .code_editor()
                        .desired_width(f32::INFINITY)
                        .desired_rows(22),
                );
            });
        });

    if trigger_save {
        let content = match app.memory_subtab {
            MemorySubTab::Soul => app.soul_buf.clone(),
            MemorySubTab::Memory => app.memory_buf.clone(),
            MemorySubTab::User => app.user_buf.clone(),
        };
        app.send_cmd(UiCommand::SaveMemory {
            target: target.to_string(),
            content,
        });
    }
}

pub fn render_skills(app: &mut HermesDesktopApp, ui: &mut egui::Ui) {
    let pal = app.palette;

    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Skills Library")
                .size(19.0)
                .strong()
                .color(pal.text),
        );
        ui.label(
            RichText::new(format!("·  {} skills", app.skills.len()))
                .size(12.5)
                .color(pal.muted),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add(
                    Button::new(RichText::new("+ New Skill").strong().color(pal.accent_text))
                        .fill(pal.accent),
                )
                .clicked()
            {
                app.selected_skill = None;
                app.skill_editor_name = "new-skill".to_string();
                app.skill_editor_buf = "---\nname: new-skill\ndescription: Describe what this skill teaches Hermes.\n---\n\n# Instructions\n\n".to_string();
            }
            if ui.button("Refresh").clicked() {
                app.send_cmd(UiCommand::LoadSkills);
            }
        });
    });
    ui.add_space(8.0);

    let avail_h = ui.available_height().max(260.0);
    ui.horizontal_top(|ui| {
        // Left: skills list
        Frame::new()
            .fill(pal.card)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(12.0)
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(260.0);
                ui.set_min_height(avail_h - 12.0);
                ScrollArea::vertical()
                    .id_salt("skills_list_scroll")
                    .max_height((avail_h - 30.0).max(160.0))
                    .show(ui, |ui| {
                        let skills_snap = app.skills.clone();
                        for s in &skills_snap {
                            let active = app.selected_skill.as_deref() == Some(s.name.as_str());
                            let fill = if active {
                                pal.accent_soft
                            } else {
                                egui::Color32::TRANSPARENT
                            };
                            if ui
                                .add_sized(
                                    [ui.available_width(), 32.0],
                                    Button::new(RichText::new(&s.name).strong().color(pal.text))
                                        .fill(fill)
                                        .stroke(Stroke::NONE),
                                )
                                .clicked()
                            {
                                app.selected_skill = Some(s.name.clone());
                                app.skill_editor_name = s.name.clone();
                                app.skill_editor_buf = s.content.clone();
                            }
                            if !s.description.is_empty() {
                                ui.label(RichText::new(&s.description).size(11.0).color(pal.muted));
                            }
                            ui.add_space(4.0);
                        }
                    });
            });

        ui.add_space(10.0);

        // Right: SKILL.md editor
        Frame::new()
            .fill(pal.card)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(12.0)
            .inner_margin(Margin::same(14))
            .show(ui, |ui| {
                ui.set_width((ui.available_width() - 4.0).max(300.0));
                ui.set_min_height(avail_h - 12.0);

                ui.horizontal(|ui| {
                    ui.label(RichText::new("Skill Name:").color(pal.muted));
                    ui.add(TextEdit::singleline(&mut app.skill_editor_name).desired_width(220.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                Button::new(
                                    RichText::new("Save SKILL.md")
                                        .strong()
                                        .color(pal.accent_text),
                                )
                                .fill(pal.accent),
                            )
                            .clicked()
                        {
                            let name = app.skill_editor_name.trim().to_string();
                            if !name.is_empty() {
                                app.send_cmd(UiCommand::SaveSkill {
                                    name,
                                    content: app.skill_editor_buf.clone(),
                                });
                            }
                        }
                    });
                });
                ui.separator();

                ScrollArea::vertical()
                    .max_height((avail_h - 76.0).max(160.0))
                    .show(ui, |ui| {
                        ui.add(
                            TextEdit::multiline(&mut app.skill_editor_buf)
                                .code_editor()
                                .desired_width(f32::INFINITY)
                                .desired_rows(24),
                        );
                    });
            });
    });
}
