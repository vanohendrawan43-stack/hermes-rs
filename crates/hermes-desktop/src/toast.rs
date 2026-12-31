//! Floating bottom-right toast notifications (auto-dismiss after 3.5s).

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
    pub fn push(&mut self, message: impl Into<String>, is_error: bool) {
        self.entries.push(ToastEntry {
            message: message.into(),
            is_error,
            created_at: Instant::now(),
        });
        if self.entries.len() > 5 {
            self.entries.remove(0);
        }
    }

    pub fn render(&mut self, ctx: &egui::Context, pal: &ThemePalette) {
        let ttl = Duration::from_millis(3500);
        self.entries.retain(|e| e.created_at.elapsed() < ttl);
        if self.entries.is_empty() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(250));

        Area::new(egui::Id::new("hermes_toasts"))
            .order(Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, egui::vec2(-18.0, -18.0))
            .show(ctx, |ui| {
                ui.vertical(|ui| {
                    for e in &self.entries {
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
                                ui.set_max_width(380.0);
                                ui.label(RichText::new(&e.message).size(13.0).color(text_col));
                            });
                    }
                });
            });
    }
}
