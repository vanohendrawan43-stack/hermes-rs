//! Operations Tabs 6–10:
//! - Tab 6: Cost & Smart Model Router (4 KPIs + 14-day native `egui::Painter` bar chart + Router form)
//! - Tab 7: Cron Jobs & Pending Approvals
//! - Tab 8: MCP Servers Manager (CRUD + live Test Connection)
//! - Tab 9: Live Telemetry Timeline
//! - Tab 10: Settings, Safe `.env` Editor & One-Click Backup `.tar.gz`

#![cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]

use egui::{
    Align, Button, ComboBox, CornerRadius, Frame, Layout, Margin, Pos2, Rect, RichText, ScrollArea,
    Sense, Stroke, TextEdit, Vec2,
};

use crate::app::HermesDesktopApp;
use crate::backend::UiCommand;

// ---------------------------------------------------------------------------
// Tab 6 — Cost & Smart Model Router
// ---------------------------------------------------------------------------

pub fn render_cost_router(app: &mut HermesDesktopApp, ui: &mut egui::Ui) {
    let pal = app.palette;

    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Cost & Smart Model Router")
                .size(19.0)
                .strong()
                .color(pal.text),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Refresh").clicked() {
                app.send_cmd(UiCommand::LoadBudgetAndRouter);
            }
        });
    });
    ui.add_space(10.0);

    ScrollArea::vertical()
        .id_salt("cost_router_scroll")
        .show(ui, |ui| {
            // 4 KPI Cards
            let total_tokens: i64 = app.budget_data.by_model.iter().map(|(_, _, t)| *t).sum();
            ui.columns(4, |cols| {
                kpi_card(
                    &mut cols[0],
                    &pal,
                    "Daily Spend",
                    &format!("${:.4}", app.budget_data.daily_spend),
                    "Last 24h",
                );
                kpi_card(
                    &mut cols[1],
                    &pal,
                    "Monthly Spend",
                    &format!("${:.4}", app.budget_data.monthly_spend),
                    "Current 30d window",
                );
                kpi_card(
                    &mut cols[2],
                    &pal,
                    "API Calls",
                    &format!("{}", app.budget_data.total_calls),
                    "Recorded ledger turns",
                );
                kpi_card(
                    &mut cols[3],
                    &pal,
                    "Total Tokens",
                    &format_compact_int(total_tokens),
                    "Across active models",
                );
            });

            ui.add_space(12.0);

            // 14-Day Vector Bar Chart via egui::Painter
            Frame::new()
                .fill(pal.card)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .corner_radius(12.0)
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("14-Day Daily Cost (USD)")
                            .size(14.0)
                            .strong()
                            .color(pal.text),
                    );
                    ui.add_space(8.0);

                    let chart_h = 150.0;
                    let chart_w = ui.available_width().max(240.0);
                    let (rect, response) =
                        ui.allocate_exact_size(Vec2::new(chart_w, chart_h), Sense::hover());
                    let painter = ui.painter_at(rect);

                    // Baseline
                    painter.line_segment(
                        [
                            Pos2::new(rect.left(), rect.bottom() - 22.0),
                            Pos2::new(rect.right(), rect.bottom() - 22.0),
                        ],
                        Stroke::new(1.0_f32, pal.border),
                    );

                    let series = &app.budget_data.daily_series;
                    if series.is_empty() {
                        painter.text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            "No spend recorded in the last 14 days",
                            egui::FontId::proportional(13.0),
                            pal.muted,
                        );
                    } else {
                        let max_cost = series.iter().map(|p| p.cost_usd).fold(0.0001_f64, f64::max);
                        let n = series.len() as f32;
                        let slot_w = (rect.width() - 16.0) / n.max(1.0);
                        let bar_w = (slot_w * 0.62).clamp(8.0, 36.0);
                        let plot_h = rect.height() - 34.0;
                        let pointer = response.hover_pos();

                        for (i, pt) in series.iter().enumerate() {
                            let ratio = (pt.cost_usd / max_cost).clamp(0.0, 1.0) as f32;
                            let h = (ratio * plot_h).max(if pt.cost_usd > 0.0 { 4.0 } else { 2.0 });
                            let cx = rect.left() + 8.0 + (i as f32 + 0.5) * slot_w;
                            let bar_rect = Rect::from_min_max(
                                Pos2::new(cx - bar_w * 0.5, rect.bottom() - 22.0 - h),
                                Pos2::new(cx + bar_w * 0.5, rect.bottom() - 22.0),
                            );
                            let hovered = pointer.map(|p| bar_rect.contains(p)).unwrap_or(false);
                            let fill = if hovered { pal.warn } else { pal.accent };
                            painter.rect_filled(bar_rect, CornerRadius::same(4), fill);

                            let day_lbl = pt.date.get(5..).unwrap_or(&pt.date);
                            painter.text(
                                Pos2::new(cx, rect.bottom() - 10.0),
                                egui::Align2::CENTER_CENTER,
                                day_lbl,
                                egui::FontId::proportional(10.0),
                                pal.muted,
                            );

                            if hovered {
                                egui::show_tooltip_at_pointer(
                                    ui.ctx(),
                                    ui.layer_id(),
                                    egui::Id::new("budget_bar_tooltip"),
                                    |ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "{}: ${:.4} ({} calls)",
                                                pt.date, pt.cost_usd, pt.calls
                                            ))
                                            .size(12.0),
                                        );
                                    },
                                );
                            }
                        }
                    }
                });

            ui.add_space(12.0);

            // Model Breakdown Proportion Bars
            Frame::new()
                .fill(pal.card)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .corner_radius(12.0)
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("Spend by Model")
                            .size(14.0)
                            .strong()
                            .color(pal.text),
                    );
                    ui.add_space(6.0);
                    if app.budget_data.by_model.is_empty() {
                        ui.label(RichText::new("No model usage recorded yet.").color(pal.muted));
                    } else {
                        let max_m = app
                            .budget_data
                            .by_model
                            .iter()
                            .map(|(_, c, _)| *c)
                            .fold(0.0001_f64, f64::max);
                        for (model, cost, tokens) in &app.budget_data.by_model {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(model).strong().color(pal.text));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "${cost:.4}  ·  {} tok",
                                            format_compact_int(*tokens)
                                        ))
                                        .size(12.0)
                                        .color(pal.muted),
                                    );
                                });
                            });
                            let frac = (*cost / max_m).clamp(0.02, 1.0) as f32;
                            let (bar_rect, _) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width().max(120.0), 8.0),
                                Sense::hover(),
                            );
                            ui.painter()
                                .rect_filled(bar_rect, CornerRadius::same(4), pal.surface2);
                            let fill_rect = Rect::from_min_max(
                                bar_rect.min,
                                Pos2::new(bar_rect.min.x + bar_rect.width() * frac, bar_rect.max.y),
                            );
                            ui.painter()
                                .rect_filled(fill_rect, CornerRadius::same(4), pal.accent);
                            ui.add_space(6.0);
                        }
                    }
                });

            ui.add_space(12.0);

            // Smart Model Router Config
            Frame::new()
                .fill(pal.card)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .corner_radius(12.0)
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("Smart Model Router")
                            .size(14.0)
                            .strong()
                            .color(pal.text),
                    );
                    ui.add_space(6.0);
                    ui.checkbox(&mut app.router_enabled, "Enable Smart Model Router");
                    ui.add_space(6.0);

                    ui.horizontal(|ui| {
                        ui.label("Fast tier:");
                        ui.add(
                            TextEdit::singleline(&mut app.router_fast_buf)
                                .hint_text("e.g. gpt-4o-mini / claude-3-5-haiku")
                                .desired_width(320.0),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label("Balanced tier:");
                        ui.add(
                            TextEdit::singleline(&mut app.router_balanced_buf)
                                .hint_text("e.g. claude-3-5-sonnet")
                                .desired_width(320.0),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label("Frontier tier:");
                        ui.add(
                            TextEdit::singleline(&mut app.router_frontier_buf)
                                .hint_text("e.g. claude-opus-4")
                                .desired_width(320.0),
                        );
                    });
                    ui.add_space(8.0);
                    if ui
                        .add(
                            Button::new(RichText::new("Save Router Config").color(pal.accent_text))
                                .fill(pal.accent),
                        )
                        .clicked()
                    {
                        app.send_cmd(UiCommand::SaveRouter {
                            enabled: app.router_enabled,
                            fast: app.router_fast_buf.trim().to_string(),
                            balanced: app.router_balanced_buf.trim().to_string(),
                            frontier: app.router_frontier_buf.trim().to_string(),
                        });
                    }
                });
        });
}

// ---------------------------------------------------------------------------
// Tab 7 — Cron Jobs & Pending Approvals
// ---------------------------------------------------------------------------

pub fn render_cron_approvals(app: &mut HermesDesktopApp, ui: &mut egui::Ui) {
    let pal = app.palette;

    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Cron Jobs & Pending Approvals")
                .size(19.0)
                .strong()
                .color(pal.text),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Refresh").clicked() {
                app.send_cmd(UiCommand::LoadCronAndApprovals);
            }
        });
    });
    ui.add_space(10.0);

    ScrollArea::vertical()
        .id_salt("cron_approvals_scroll")
        .show(ui, |ui| {
            // Pending Approvals section
            Frame::new()
                .fill(pal.card)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .corner_radius(12.0)
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(format!(
                            "Pending Approvals ({})",
                            app.pending_approvals.len()
                        ))
                        .size(14.0)
                        .strong()
                        .color(pal.text),
                    );
                    ui.add_space(6.0);
                    if app.pending_approvals.is_empty() {
                        ui.label(
                            RichText::new("No pending approval requests right now.")
                                .color(pal.muted),
                        );
                    } else {
                        let snapshot = app.pending_approvals.clone();
                        for req in &snapshot {
                            Frame::new()
                                .fill(pal.surface2)
                                .corner_radius(8.0)
                                .inner_margin(10)
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        RichText::new(format!(
                                            "Session {} — {}",
                                            req.session_id, req.reason
                                        ))
                                        .strong()
                                        .color(pal.text),
                                    );
                                    if !req.command.is_empty() {
                                        ui.label(
                                            RichText::new(&req.command)
                                                .size(12.0)
                                                .monospace()
                                                .color(pal.muted),
                                        );
                                    }
                                    ui.add_space(4.0);
                                    ui.horizontal(|ui| {
                                        if ui
                                            .add(
                                                Button::new(
                                                    RichText::new("Allow Once")
                                                        .color(pal.accent_text),
                                                )
                                                .fill(pal.accent),
                                            )
                                            .clicked()
                                        {
                                            app.send_cmd(UiCommand::ResolveApproval {
                                                request_id: req.request_id.clone(),
                                                decision: "allow_once".to_string(),
                                            });
                                        }
                                        if ui.button("Allow Session").clicked() {
                                            app.send_cmd(UiCommand::ResolveApproval {
                                                request_id: req.request_id.clone(),
                                                decision: "allow_session".to_string(),
                                            });
                                        }
                                        if ui
                                            .add(
                                                Button::new(
                                                    RichText::new("Deny").color(pal.danger),
                                                )
                                                .fill(pal.danger_bg),
                                            )
                                            .clicked()
                                        {
                                            app.send_cmd(UiCommand::ResolveApproval {
                                                request_id: req.request_id.clone(),
                                                decision: "deny".to_string(),
                                            });
                                        }
                                    });
                                });
                            ui.add_space(6.0);
                        }
                    }
                });

            ui.add_space(12.0);

            // Create Cron Job form
            Frame::new()
                .fill(pal.card)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .corner_radius(12.0)
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("Schedule New Cron Job")
                            .size(14.0)
                            .strong()
                            .color(pal.text),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label("Name:");
                        ui.add(
                            TextEdit::singleline(&mut app.cron_name_buf)
                                .hint_text("morning-briefing")
                                .desired_width(180.0),
                        );
                        ui.label("Schedule:");
                        ui.add(
                            TextEdit::singleline(&mut app.cron_schedule_buf)
                                .hint_text("0 9 * * * or every 30m")
                                .desired_width(180.0),
                        );
                    });
                    ui.add_space(4.0);
                    ui.label("Prompt:");
                    ui.add(
                        TextEdit::multiline(&mut app.cron_prompt_buf)
                            .desired_rows(2)
                            .desired_width(f32::INFINITY),
                    );
                    ui.add_space(6.0);
                    if ui
                        .add(
                            Button::new(RichText::new("+ Add Cron Job").color(pal.accent_text))
                                .fill(pal.accent),
                        )
                        .clicked()
                    {
                        let name = app.cron_name_buf.trim().to_string();
                        let schedule = app.cron_schedule_buf.trim().to_string();
                        let prompt = app.cron_prompt_buf.trim().to_string();
                        if !schedule.is_empty() && !prompt.is_empty() {
                            app.send_cmd(UiCommand::CreateCron {
                                name,
                                schedule,
                                prompt,
                            });
                            app.cron_name_buf.clear();
                            app.cron_prompt_buf.clear();
                        }
                    }
                });

            ui.add_space(12.0);

            // Scheduled Cron Jobs list
            Frame::new()
                .fill(pal.card)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .corner_radius(12.0)
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(format!("Scheduled Jobs ({})", app.cron_jobs.len()))
                            .size(14.0)
                            .strong()
                            .color(pal.text),
                    );
                    ui.add_space(6.0);
                    let jobs = app.cron_jobs.clone();
                    if jobs.is_empty() {
                        ui.label(RichText::new("No cron jobs configured.").color(pal.muted));
                    } else {
                        for job in &jobs {
                            Frame::new()
                                .fill(pal.surface2)
                                .corner_radius(8.0)
                                .inner_margin(10)
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        let title = job
                                            .name
                                            .as_deref()
                                            .filter(|s| !s.is_empty())
                                            .unwrap_or(&job.id);
                                        ui.label(RichText::new(title).strong().color(pal.text));
                                        ui.label(
                                            RichText::new(format!("·  {}", job.schedule))
                                                .monospace()
                                                .size(12.0)
                                                .color(pal.accent),
                                        );
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if ui
                                                    .small_button(
                                                        RichText::new("Delete").color(pal.danger),
                                                    )
                                                    .clicked()
                                                {
                                                    app.send_cmd(UiCommand::DeleteCron(
                                                        job.id.clone(),
                                                    ));
                                                }
                                            },
                                        );
                                    });
                                    ui.label(
                                        RichText::new(&job.prompt).size(12.5).color(pal.muted),
                                    );
                                });
                            ui.add_space(6.0);
                        }
                    }
                });
        });
}

// ---------------------------------------------------------------------------
// Tab 8 — MCP Servers Manager
// ---------------------------------------------------------------------------

pub fn render_mcp(app: &mut HermesDesktopApp, ui: &mut egui::Ui) {
    let pal = app.palette;

    ui.horizontal(|ui| {
        ui.label(
            RichText::new("MCP Servers")
                .size(19.0)
                .strong()
                .color(pal.text),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Refresh").clicked() {
                app.send_cmd(UiCommand::LoadMcp);
            }
        });
    });
    ui.add_space(10.0);

    ScrollArea::vertical().id_salt("mcp_scroll").show(ui, |ui| {
        // Add / Edit MCP form
        Frame::new()
            .fill(pal.card)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(12.0)
            .inner_margin(Margin::same(14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Add / Update MCP Server")
                        .size(14.0)
                        .strong()
                        .color(pal.text),
                );
                ui.add_space(6.0);

                ui.horizontal_wrapped(|ui| {
                    ui.label("Name:");
                    ui.add(TextEdit::singleline(&mut app.mcp_form.name).desired_width(160.0));
                    ui.label("Transport:");
                    ComboBox::from_id_salt("mcp_transport_combo")
                        .selected_text(&app.mcp_form.transport)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut app.mcp_form.transport,
                                "stdio".to_string(),
                                "stdio",
                            );
                            ui.selectable_value(
                                &mut app.mcp_form.transport,
                                "http".to_string(),
                                "http",
                            );
                        });
                    ui.checkbox(&mut app.mcp_form.enabled, "Enabled");
                    ui.checkbox(&mut app.mcp_form.deferred, "Deferred");
                });
                ui.add_space(4.0);
                if app.mcp_form.transport == "stdio" {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Command:");
                        ui.add(
                            TextEdit::singleline(&mut app.mcp_form.command)
                                .hint_text("npx / uvx / binary")
                                .desired_width(180.0),
                        );
                        ui.label("Args:");
                        ui.add(
                            TextEdit::singleline(&mut app.mcp_form.args)
                                .hint_text("space-separated args")
                                .desired_width(240.0),
                        );
                    });
                } else {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("URL:");
                        ui.add(
                            TextEdit::singleline(&mut app.mcp_form.url)
                                .hint_text("http://127.0.0.1:8080/mcp")
                                .desired_width(260.0),
                        );
                        ui.label("Bearer Token:");
                        ui.add(
                            TextEdit::singleline(&mut app.mcp_form.bearer_token)
                                .password(true)
                                .hint_text("leave empty to keep existing")
                                .desired_width(180.0),
                        );
                    });
                }
                ui.add_space(6.0);
                if ui
                    .add(
                        Button::new(RichText::new("Save MCP Server").color(pal.accent_text))
                            .fill(pal.accent),
                    )
                    .clicked()
                {
                    let name = app.mcp_form.name.trim().to_string();
                    if !name.is_empty() {
                        let args = app
                            .mcp_form
                            .args
                            .split_whitespace()
                            .map(str::to_string)
                            .collect();
                        app.send_cmd(UiCommand::SaveMcp {
                            name,
                            transport: app.mcp_form.transport.clone(),
                            command: app.mcp_form.command.trim().to_string(),
                            args,
                            url: app.mcp_form.url.trim().to_string(),
                            bearer_token: app.mcp_form.bearer_token.trim().to_string(),
                            enabled: app.mcp_form.enabled,
                            deferred: app.mcp_form.deferred,
                        });
                    }
                }
            });

        ui.add_space(12.0);

        // Configured servers list
        let servers = app.mcp_servers.clone();
        if servers.is_empty() {
            ui.label(RichText::new("No MCP servers configured.").color(pal.muted));
        } else {
            for srv in &servers {
                Frame::new()
                    .fill(pal.card)
                    .stroke(Stroke::new(1.0_f32, pal.border))
                    .corner_radius(12.0)
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&srv.name).size(14.0).strong().color(pal.text));
                            ui.label(
                                RichText::new(format!(
                                    "[{} · {}]",
                                    srv.transport,
                                    if srv.enabled { "enabled" } else { "disabled" }
                                ))
                                .size(12.0)
                                .color(pal.muted),
                            );
                            if srv.has_bearer_token {
                                ui.label(
                                    RichText::new("[Token set]").size(11.5).color(pal.accent_fg),
                                );
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .small_button(RichText::new("Delete").color(pal.danger))
                                    .clicked()
                                {
                                    app.send_cmd(UiCommand::DeleteMcp(srv.name.clone()));
                                }
                                if ui.small_button("Edit").clicked() {
                                    app.mcp_form.name = srv.name.clone();
                                    app.mcp_form.transport = srv.transport.clone();
                                    app.mcp_form.command = srv.command.clone();
                                    app.mcp_form.args = srv.args.clone();
                                    app.mcp_form.url = srv.url.clone();
                                    app.mcp_form.bearer_token.clear();
                                    app.mcp_form.enabled = srv.enabled;
                                    app.mcp_form.deferred = srv.deferred;
                                }
                                if ui.small_button("Test Connection").clicked() {
                                    app.send_cmd(UiCommand::TestMcp(srv.name.clone()));
                                }
                            });
                        });
                        let target = if srv.transport == "stdio" {
                            format!("{} {}", srv.command, srv.args)
                        } else {
                            srv.url.clone()
                        };
                        ui.label(
                            RichText::new(target)
                                .size(12.0)
                                .monospace()
                                .color(pal.muted),
                        );

                        if let Some((ok, tools, err)) = app.mcp_test_results.get(&srv.name) {
                            ui.add_space(4.0);
                            if *ok {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "OK Connected ({} tools):",
                                            tools.len()
                                        ))
                                        .size(12.0)
                                        .strong()
                                        .color(pal.accent_fg),
                                    );
                                    for t in tools.iter().take(16) {
                                        ui.add(
                                            Button::new(
                                                RichText::new(t).size(11.0).color(pal.accent_fg),
                                            )
                                            .fill(pal.accent_soft)
                                            .stroke(Stroke::NONE)
                                            .corner_radius(6.0)
                                            .wrap_mode(egui::TextWrapMode::Extend)
                                            .sense(egui::Sense::hover()),
                                        );
                                    }
                                });
                            } else {
                                ui.label(
                                    RichText::new(format!(
                                        "ERR Test failed: {}",
                                        err.as_deref().unwrap_or("unknown error")
                                    ))
                                    .size(12.0)
                                    .color(pal.danger),
                                );
                            }
                        }
                    });
                ui.add_space(8.0);
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Tab 9 — Live Telemetry
// ---------------------------------------------------------------------------

pub fn render_telemetry(app: &mut HermesDesktopApp, ui: &mut egui::Ui) {
    let pal = app.palette;

    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Live Telemetry")
                .size(19.0)
                .strong()
                .color(pal.text),
        );
        ui.label(
            RichText::new(format!("·  {} events", app.telemetry_events.len()))
                .size(12.5)
                .color(pal.muted),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Clear").clicked() {
                app.telemetry_events.clear();
            }
        });
    });
    ui.add_space(10.0);

    ScrollArea::vertical().id_salt("telemetry_scroll").show(ui, |ui| {
        if !app.error_history.is_empty() {
            Frame::new()
                .fill(pal.danger_bg)
                .stroke(Stroke::new(1.0_f32, pal.danger))
                .corner_radius(10.0)
                .inner_margin(Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("Error History ({})", app.error_history.len()))
                                .size(13.5)
                                .strong()
                                .color(pal.danger),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button("Clear Errors").clicked() {
                                app.error_history.clear();
                            }
                            if ui.small_button("Copy All").clicked() {
                                let joined = app
                                    .error_history
                                    .iter()
                                    .map(|(ts, m)| format!("[{ts}] {m}"))
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                ui.ctx().copy_text(joined);
                            }
                        });
                    });
                    ui.add_space(4.0);
                    for (ts, err) in app.error_history.iter().rev() {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("[{ts}] {err}"))
                                    .size(12.0)
                                    .monospace()
                                    .color(pal.danger),
                            )
                            .wrap()
                            .selectable(true),
                        );
                    }
                });
            ui.add_space(10.0);
        }

        if app.telemetry_events.is_empty() {
            ui.label(
                RichText::new("No telemetry events yet. Send a chat message or run a tool to see live traces.")
                    .color(pal.muted),
            );
            return;
        }
        for ev in app.telemetry_events.iter().rev() {
            Frame::new()
                .fill(pal.card)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .corner_radius(10.0)
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        Frame::new()
                            .fill(pal.accent_soft)
                            .corner_radius(6.0)
                            .inner_margin(Margin::symmetric(6, 2))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(format!("{:?}", ev.kind))
                                        .size(11.0)
                                        .strong()
                                        .color(pal.accent),
                                );
                            });
                        ui.label(RichText::new(&ev.label).size(13.0).color(pal.text));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if let Some(ms) = ev.duration_ms {
                                ui.label(
                                    RichText::new(format!("{ms} ms"))
                                        .size(11.5)
                                        .monospace()
                                        .color(pal.warn),
                                );
                            }
                            ui.label(
                                RichText::new(&ev.timestamp)
                                    .size(11.0)
                                    .monospace()
                                    .color(pal.muted),
                            );
                        });
                    });
                });
            ui.add_space(4.0);
        }
    });
}

// ---------------------------------------------------------------------------
// Tab 10 — Settings, Safe `.env` Editor & One-Click Backup
// ---------------------------------------------------------------------------

pub fn render_settings(app: &mut HermesDesktopApp, ui: &mut egui::Ui) {
    let pal = app.palette;

    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Settings & Safe .env Editor")
                .size(19.0)
                .strong()
                .color(pal.text),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add(
                    Button::new(RichText::new("Export Backup (.tar.gz)").color(pal.accent_text))
                        .fill(pal.accent),
                )
                .clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .set_file_name("hermes-backup.tar.gz")
                    .add_filter("Gzipped Tarball", &["gz", "tgz"])
                    .save_file()
            {
                app.send_cmd(UiCommand::ExportBackup(path));
            }
            if ui.button("Reload").clicked() {
                app.send_cmd(UiCommand::LoadSettings);
            }
        });
    });
    ui.add_space(10.0);

    ScrollArea::vertical()
        .id_salt("settings_scroll")
        .show(ui, |ui| {
            // Core Config Card
            Frame::new()
                .fill(pal.card)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .corner_radius(12.0)
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("Model & Runtime Settings")
                            .size(14.0)
                            .strong()
                            .color(pal.text),
                    );
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Default Model:");
                        ui.add(
                            TextEdit::singleline(&mut app.settings.model_default)
                                .desired_width(240.0),
                        );
                        ui.label("Provider:");
                        ui.add(
                            TextEdit::singleline(&mut app.settings.model_provider)
                                .desired_width(150.0),
                        );
                    });
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut app.settings.semantic_enabled, "Semantic Memory");
                        ui.checkbox(&mut app.settings.os_sandbox_enabled, "OS Process Sandbox");
                        ui.checkbox(&mut app.settings.budget_enabled, "Budget Guard");
                    });
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Daily USD:");
                        ui.add(
                            TextEdit::singleline(&mut app.settings.daily_limit).desired_width(80.0),
                        );
                        ui.label("Monthly USD:");
                        ui.add(
                            TextEdit::singleline(&mut app.settings.monthly_limit)
                                .desired_width(80.0),
                        );
                        ui.label("Session USD:");
                        ui.add(
                            TextEdit::singleline(&mut app.settings.session_limit)
                                .desired_width(80.0),
                        );
                    });
                    ui.add_space(8.0);
                    if ui
                        .add(
                            Button::new(RichText::new("Save Settings").color(pal.accent_text))
                                .fill(pal.accent),
                        )
                        .clicked()
                    {
                        app.send_cmd(UiCommand::SaveSettings {
                            model_default: app.settings.model_default.trim().to_string(),
                            model_provider: app.settings.model_provider.trim().to_string(),
                            max_spawn_depth: app.settings.max_spawn_depth,
                            max_concurrent_children: app.settings.max_concurrent_children,
                            semantic_enabled: app.settings.semantic_enabled,
                            os_sandbox_enabled: app.settings.os_sandbox_enabled,
                            budget_enabled: app.settings.budget_enabled,
                            daily_limit: app.settings.daily_limit.trim().parse::<f64>().ok(),
                            monthly_limit: app.settings.monthly_limit.trim().parse::<f64>().ok(),
                            session_limit: app.settings.session_limit.trim().parse::<f64>().ok(),
                        });
                    }
                });

            ui.add_space(12.0);

            // Safe .env Editor Card
            Frame::new()
                .fill(pal.card)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .corner_radius(12.0)
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("Safe .env Secrets Editor (Masked Previews Only)")
                            .size(14.0)
                            .strong()
                            .color(pal.text),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label("Key:");
                        ui.add(
                            TextEdit::singleline(&mut app.env_key_buf)
                                .hint_text("OPENAI_API_KEY")
                                .desired_width(200.0),
                        );
                        ui.label("Value:");
                        ui.add(
                            TextEdit::singleline(&mut app.env_val_buf)
                                .password(true)
                                .hint_text("sk-...")
                                .desired_width(240.0),
                        );
                        if ui
                            .add(
                                Button::new(RichText::new("Save Key").color(pal.accent_text))
                                    .fill(pal.accent),
                            )
                            .clicked()
                        {
                            let key = app.env_key_buf.trim().to_string();
                            if !key.is_empty() {
                                app.send_cmd(UiCommand::SaveEnvKey {
                                    key,
                                    value: app.env_val_buf.clone(),
                                    delete: false,
                                });
                                app.env_val_buf.clear();
                            }
                        }
                    });
                    ui.add_space(8.0);

                    let rows = app.settings.env_entries.clone();
                    if rows.is_empty() {
                        ui.label(RichText::new("No .env keys found.").color(pal.muted));
                    } else {
                        for row in &rows {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(&row.key).monospace().strong().color(pal.text),
                                );
                                ui.label(
                                    RichText::new(&row.masked_preview)
                                        .monospace()
                                        .color(pal.muted),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui
                                        .small_button(RichText::new("Delete").color(pal.danger))
                                        .clicked()
                                    {
                                        app.send_cmd(UiCommand::SaveEnvKey {
                                            key: row.key.clone(),
                                            value: String::new(),
                                            delete: true,
                                        });
                                    }
                                    if ui.small_button("Edit").clicked() {
                                        app.env_key_buf = row.key.clone();
                                        app.env_val_buf.clear();
                                    }
                                });
                            });
                        }
                    }
                });
        });
}

fn kpi_card(
    ui: &mut egui::Ui,
    pal: &crate::theme::ThemePalette,
    title: &str,
    value: &str,
    sub: &str,
) {
    Frame::new()
        .fill(pal.card)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(12.0)
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).size(11.5).color(pal.muted));
            ui.add_space(4.0);
            ui.label(RichText::new(value).size(20.0).strong().color(pal.text));
            ui.label(RichText::new(sub).size(11.0).color(pal.muted));
        });
}

fn format_compact_int(n: i64) -> String {
    if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}
