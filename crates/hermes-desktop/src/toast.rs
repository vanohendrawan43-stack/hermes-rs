//! Floating top-right toast notifications (auto-dismiss after 3.5s info / 7s error,
//! with 3s identical-message deduplication so toasts never cover the bottom Composer).

#![cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]

use std::time::{Duration, Instant};

use egui::{Align2, Area, Frame, Margin, Order, RichText, Stroke};

use crate::theme::ThemePalette;

#[derive(Debug, Clone)]
struct ToastEntry {
    message: String,
    is_error: bool,
    created_at: Instant,
}

#[derive(Default)]
pub struct ToastManager {
    entries: Vec<ToastEntry>,
}

impl ToastManager {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn push(&mut self, message: impl Into<String>, is_error: bool) {
        let msg = message.into();
        let now = Instant::now();
        // Deduplicate identical messages arriving within 3 seconds by refreshing TTL instead of stacking.
        if let Some(existing) = self.entries.iter_mut().rev().find(|e| {
            e.message == msg
                && e.is_error == is_error
                && e.created_at.elapsed() < Duration::from_secs(3)
        }) {
            existing.created_at = now;
            return;
        }
        self.entries.push(ToastEntry {
            message: msg,
            is_error,
            created_at: now,
        });
        if self.entries.len() > 5 {
            self.entries.remove(0);
        }
    }

    pub fn render(&mut self, ctx: &egui::Context, pal: &ThemePalette) {
        let now_ok = |e: &ToastEntry| {
            let ttl = if e.is_error {
                Duration::from_millis(7000)
            } else {
                Duration::from_millis(3500)
            };
            e.created_at.elapsed() < ttl
        };
        self.entries.retain(now_ok);
        if self.entries.is_empty() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(250));

        let mut dismiss_idx: Option<usize> = None;
        Area::new(egui::Id::new("hermes_toasts"))
            .order(Order::Foreground)
            .anchor(Align2::RIGHT_TOP, egui::vec2(-16.0, 14.0))
            .show(ctx, |ui| {
                ui.vertical(|ui| {
                    for (idx, e) in self.entries.iter().enumerate() {
                        let (fill, border, text_col) = if e.is_error {
                            (pal.danger_bg, pal.danger, pal.danger)
                        } else {
                            (pal.card, pal.accent, pal.text)
                        };
                        Frame::new()
                            .fill(fill)
                            .stroke(Stroke::new(1.5_f32, border))
                            .corner_radius(12.0)
                            .inner_margin(Margin::symmetric(14, 10))
                            .show(ui, |ui| {
                                ui.set_max_width(420.0);
                                ui.horizontal_top(|ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&e.message).size(13.0).color(text_col),
                                        )
                                        .wrap()
                                        .selectable(true),
                                    );
                                    if e.is_error {
                                        if ui
                                            .small_button("Copy")
                                            .on_hover_text("Copy error to clipboard")
                                            .clicked()
                                        {
                                            ui.ctx().copy_text(e.message.clone());
                                        }
                                        if ui.small_button("×").clicked() {
                                            dismiss_idx = Some(idx);
                                        }
                                    }
                                });
                            });
                    }
                });
            });
        if let Some(i) = dismiss_idx
            && i < self.entries.len()
        {
            self.entries.remove(i);
        }
    }
}
