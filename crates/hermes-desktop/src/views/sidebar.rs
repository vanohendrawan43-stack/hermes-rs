//! Fixed 256px left sidebar: Brand, Theme toggle, Profile Switcher, Recent Sessions, Navigation & Footer.

#![cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]

use egui::{Button, ComboBox, Frame, Margin, RichText, ScrollArea, SidePanel, Stroke};

use crate::app::{ActiveTab, HermesDesktopApp};
use crate::backend::UiCommand;
use crate::prefs::ThemeMode;

pub fn render_sidebar(app: &mut HermesDesktopApp, ctx: &egui::Context) {
    let pal = app.palette;
    SidePanel::left("hermes_sidebar")
        .exact_width(256.0)
        .resizable(false)
        .frame(
            Frame::new()
                .fill(pal.sidebar_bg)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .inner_margin(Margin::symmetric(12, 14)),
        )
        .show(ctx, |ui| {
            // Brand Header + Theme Toggle
            ui.horizontal(|ui| {
                ui.add(
                    egui::Image::from_bytes(
                        "bytes://app-icon.png",
                        include_bytes!("../../assets/app-icon.png"),
                    )
                    .fit_to_exact_size(egui::vec2(28.0, 28.0))
                    .corner_radius(7.0),
                );
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("Hermes Workspace")
                            .size(15.5)
                            .strong()
                            .color(pal.text),
                    );
                    let status_text = if app.is_streaming {
                        "Streaming..."
                    } else {
                        "Ready"
                    };
                    let status_col = if app.is_streaming {
                        pal.warn
                    } else {
                        pal.accent_fg
                    };
                    ui.horizontal(|ui| {
                        let (dot_rect, _) =
                            ui.allocate_exact_size(egui::vec2(8.0, 14.0), egui::Sense::hover());
                        ui.painter()
                            .circle_filled(dot_rect.center(), 3.5, status_col);
                        ui.label(RichText::new(status_text).size(11.5).color(status_col));
                    });
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let toggle_lbl = match app.prefs.theme {
                        ThemeMode::Light => "Dark",
                        ThemeMode::Dark => "Light",
                    };
                    if ui
                        .small_button(RichText::new(toggle_lbl).size(11.5))
                        .on_hover_text("Toggle Warm Light / Dark Espresso theme")
                        .clicked()
                    {
                        app.toggle_theme(ctx);
                    }
                });
            });

            ui.add_space(10.0);

            // Profile Switcher + New Profile button
            ui.label(
                RichText::new("PROFILE")
                    .size(10.5)
                    .strong()
                    .color(pal.muted),
            );
            ui.horizontal(|ui| {
                let mut selected_profile = app.active_profile.clone();
                ComboBox::from_id_salt("profile_switcher")
                    .width(184.0)
                    .selected_text(&selected_profile)
                    .show_ui(ui, |ui| {
                        for p in &app.profiles {
                            ui.selectable_value(&mut selected_profile, p.name.clone(), &p.name);
                        }
                    });
                if selected_profile != app.active_profile {
                    app.send_cmd(UiCommand::SwitchProfile(selected_profile));
                }
                if ui
                    .button("+")
                    .on_hover_text("Create new agent profile")
                    .clicked()
                {
                    app.new_profile_modal.open = true;
                }
            });

            ui.add_space(8.0);

            // + New Chat button
            if ui
                .add_sized(
                    [ui.available_width(), 32.0],
                    Button::new(RichText::new("+ New Chat").strong().color(pal.accent_text))
                        .fill(pal.accent),
                )
                .clicked()
            {
                app.active_tab = ActiveTab::Chat;
                app.send_cmd(UiCommand::NewSession);
            }

            ui.add_space(10.0);

            // Recent Sessions right below + New Chat (immediately visible without scrolling to bottom)
            ui.label(
                RichText::new("RECENT SESSIONS")
                    .size(10.5)
                    .strong()
                    .color(pal.muted),
            );
            ScrollArea::vertical()
                .id_salt("sidebar_sessions_scroll")
                .max_height(130.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let sessions_snapshot = app.sessions.clone();
                    if sessions_snapshot.is_empty() {
                        ui.label(
                            RichText::new("No sessions yet")
                                .size(11.5)
                                .italics()
                                .color(pal.muted),
                        );
                    } else {
                        for sess in sessions_snapshot.iter().take(12) {
                            let is_active = sess.id == app.active_session_id;
                            ui.horizontal(|ui| {
                                let label = truncate_chars(&sess.title, 22);
                                let fill = if is_active {
                                    pal.accent_soft
                                } else {
                                    egui::Color32::TRANSPARENT
                                };
                                let text_col = if is_active { pal.accent_fg } else { pal.text };
                                if ui
                                    .add_sized(
                                        [ui.available_width() - 26.0, 24.0],
                                        Button::new(
                                            RichText::new(label).size(12.0).color(text_col),
                                        )
                                        .fill(fill)
                                        .stroke(Stroke::NONE),
                                    )
                                    .clicked()
                                {
                                    app.active_tab = ActiveTab::Chat;
                                    app.send_cmd(UiCommand::SelectSession(sess.id.clone()));
                                }
                                if ui
                                    .small_button(RichText::new("×").color(pal.muted))
                                    .on_hover_text("Archive session")
                                    .clicked()
                                {
                                    app.send_cmd(UiCommand::DeleteSession(sess.id.clone()));
                                }
                            });
                        }
                    }
                });

            ui.add_space(8.0);
            ui.separator();
            ui.add_space(6.0);

            // Main scrollable navigation: Workspace & Operations
            let footer_h = 74.0;
            let mid_h = (ui.available_height() - footer_h).max(120.0);
            ScrollArea::vertical()
                .id_salt("sidebar_scroll")
                .max_height(mid_h)
                .show(ui, |ui| {
                    ui.label(
                        RichText::new("WORKSPACE")
                            .size(10.5)
                            .strong()
                            .color(pal.muted),
                    );
                    nav_button(app, ui, ActiveTab::Chat, "Chat");
                    nav_button(app, ui, ActiveTab::Kanban, "Kanban Board");
                    nav_button(app, ui, ActiveTab::Files, "Workspace Files");
                    nav_button(app, ui, ActiveTab::Memory, "Memory & Persona");
                    nav_button(app, ui, ActiveTab::Skills, "Skills");

                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("OPERATIONS")
                            .size(10.5)
                            .strong()
                            .color(pal.muted),
                    );
                    nav_button(app, ui, ActiveTab::CostRouter, "Cost & Router");
                    let approvals_badge = if app.pending_approvals.is_empty() {
                        "Cron & Approvals".to_string()
                    } else {
                        format!("Cron & Approvals ({})", app.pending_approvals.len())
                    };
                    nav_button(app, ui, ActiveTab::CronApprovals, &approvals_badge);
                    nav_button(app, ui, ActiveTab::Mcp, "MCP Servers");
                    nav_button(app, ui, ActiveTab::Telemetry, "Live Telemetry");
                    nav_button(app, ui, ActiveTab::Settings, "Settings");
                });

            ui.add_space(6.0);
            // Compact Footer
            Frame::new()
                .fill(pal.card)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .corner_radius(10.0)
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let model_short = if app.active_model.is_empty() {
                        "default".to_string()
                    } else {
                        truncate_chars(&app.active_model, 26)
                    };
                    ui.label(
                        RichText::new(model_short)
                            .size(11.5)
                            .strong()
                            .color(pal.text),
                    );
                    ui.label(
                        RichText::new(format!(
                            "MCP: {}  ·  Router: {}",
                            app.mcp_count,
                            if app.router_enabled { "ON" } else { "OFF" }
                        ))
                        .size(11.0)
                        .color(pal.muted),
                    );
                });
        });
}

fn nav_button(app: &mut HermesDesktopApp, ui: &mut egui::Ui, tab: ActiveTab, label: &str) {
    let pal = app.palette;
    let active = app.active_tab == tab;
    let fill = if active {
        pal.accent_soft
    } else {
        egui::Color32::TRANSPARENT
    };
    let text_col = if active { pal.accent_fg } else { pal.text };
    let text = if active {
        RichText::new(label).size(13.0).strong().color(text_col)
    } else {
        RichText::new(label).size(13.0).color(text_col)
    };
    if ui
        .add_sized(
            [ui.available_width(), 28.0],
            Button::new(text).fill(fill).stroke(Stroke::NONE),
        )
        .clicked()
    {
        app.switch_tab(tab);
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}
