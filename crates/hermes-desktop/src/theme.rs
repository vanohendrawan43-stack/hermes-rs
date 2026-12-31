//! Warm Light Porcelain & Warm Dark Espresso `egui::Visuals` theme engine.

#![cfg(any(target_os = "windows", target_os = "macos", feature = "linux-gui"))]

use std::sync::Arc;

use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Stroke, Style, Visuals};

use crate::prefs::ThemeMode;

/// Loads crisp native Windows system fonts (`Segoe UI` + `Consolas`) with safe fallback
/// to `egui`'s bundled fonts if unavailable.
pub fn install_system_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut changed = false;

    #[cfg(target_os = "windows")]
    {
        if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
            fonts
                .font_data
                .insert("segoe_ui".to_owned(), Arc::new(FontData::from_owned(bytes)));
            if let Some(fam) = fonts.families.get_mut(&FontFamily::Proportional) {
                fam.insert(0, "segoe_ui".to_owned());
            }
            changed = true;
        }
        if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\consola.ttf") {
            fonts
                .font_data
                .insert("consolas".to_owned(), Arc::new(FontData::from_owned(bytes)));
            if let Some(fam) = fonts.families.get_mut(&FontFamily::Monospace) {
                fam.insert(0, "consolas".to_owned());
            }
            changed = true;
        }
    }

    if changed {
        ctx.set_fonts(fonts);
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub bg: Color32,
    pub sidebar_bg: Color32,
    pub card: Color32,
    pub surface2: Color32,
    pub border: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub accent_fg: Color32,
    pub accent_soft: Color32,
    pub accent_text: Color32,
    pub user_bubble: Color32,
    pub code_bg: Color32,
    pub warn: Color32,
    pub warn_bg: Color32,
    pub danger: Color32,
    pub danger_bg: Color32,
}

impl ThemePalette {
    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Light => Self {
                bg: Color32::from_rgb(0xF6, 0xF3, 0xEE),
                sidebar_bg: Color32::from_rgb(0xF2, 0xEE, 0xE7),
                card: Color32::from_rgb(0xFA, 0xF8, 0xF4),
                surface2: Color32::from_rgb(0xEF, 0xEC, 0xE6),
                border: Color32::from_rgb(0xE4, 0xDF, 0xD6),
                text: Color32::from_rgb(0x1C, 0x19, 0x17),
                muted: Color32::from_rgb(0x78, 0x71, 0x6C),
                accent: Color32::from_rgb(0x2F, 0x6B, 0x56),
                accent_fg: Color32::from_rgb(0x2F, 0x6B, 0x56),
                accent_soft: Color32::from_rgb(0xE3, 0xEF, 0xEA),
                accent_text: Color32::WHITE,
                user_bubble: Color32::from_rgb(0xED, 0xE8, 0xDF),
                code_bg: Color32::from_rgb(0xF0, 0xEC, 0xE4),
                warn: Color32::from_rgb(0xB4, 0x53, 0x09),
                warn_bg: Color32::from_rgb(0xFE, 0xF3, 0xC7),
                danger: Color32::from_rgb(0xB9, 0x1C, 0x1C),
                danger_bg: Color32::from_rgb(0xFE, 0xE2, 0xE2),
            },
            ThemeMode::Dark => Self {
                bg: Color32::from_rgb(0x14, 0x12, 0x10),
                sidebar_bg: Color32::from_rgb(0x1A, 0x17, 0x15),
                card: Color32::from_rgb(0x1F, 0x1C, 0x19),
                surface2: Color32::from_rgb(0x29, 0x25, 0x21),
                border: Color32::from_rgb(0x32, 0x2D, 0x28),
                text: Color32::from_rgb(0xF4, 0xF0, 0xE8),
                muted: Color32::from_rgb(0xA3, 0x9B, 0x90),
                accent: Color32::from_rgb(0x3D, 0x83, 0x6A),
                accent_fg: Color32::from_rgb(0x8E, 0xD0, 0xB5),
                accent_soft: Color32::from_rgb(0x1E, 0x33, 0x2B),
                accent_text: Color32::WHITE,
                user_bubble: Color32::from_rgb(0x2A, 0x25, 0x20),
                code_bg: Color32::from_rgb(0x18, 0x15, 0x13),
                warn: Color32::from_rgb(0xFB, 0xBF, 0x24),
                warn_bg: Color32::from_rgb(0x34, 0x28, 0x14),
                danger: Color32::from_rgb(0xFC, 0xA5, 0xA5),
                danger_bg: Color32::from_rgb(0x3B, 0x1D, 0x1D),
            },
        }
    }
}

pub fn apply_theme(ctx: &egui::Context, mode: ThemeMode) -> ThemePalette {
    let pal = ThemePalette::for_mode(mode);
    let mut visuals = match mode {
        ThemeMode::Light => Visuals::light(),
        ThemeMode::Dark => Visuals::dark(),
    };
    visuals.panel_fill = pal.bg;
    visuals.window_fill = pal.card;
    visuals.extreme_bg_color = pal.card;
    visuals.faint_bg_color = pal.surface2;
    visuals.code_bg_color = pal.code_bg;
    visuals.override_text_color = Some(pal.text);
    visuals.selection.bg_fill = pal.accent_soft;
    visuals.selection.stroke = Stroke::new(1.0_f32, pal.accent);
    visuals.window_corner_radius = CornerRadius::same(14);
    visuals.menu_corner_radius = CornerRadius::same(12);
    visuals.window_stroke = Stroke::new(1.0_f32, pal.border);

    let r = CornerRadius::same(10);
    visuals.widgets.noninteractive.bg_fill = pal.card;
    visuals.widgets.noninteractive.weak_bg_fill = pal.surface2;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, pal.border);
    visuals.widgets.noninteractive.corner_radius = r;

    visuals.widgets.inactive.bg_fill = pal.surface2;
    visuals.widgets.inactive.weak_bg_fill = pal.surface2;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, pal.border);
    visuals.widgets.inactive.corner_radius = r;

    visuals.widgets.hovered.bg_fill = pal.surface2;
    visuals.widgets.hovered.weak_bg_fill = pal.surface2;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, pal.accent);
    visuals.widgets.hovered.corner_radius = r;

    visuals.widgets.active.bg_fill = pal.accent;
    visuals.widgets.active.weak_bg_fill = pal.accent;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, pal.accent);
    visuals.widgets.active.corner_radius = r;

    let mut style = Style {
        visuals,
        ..Default::default()
    };
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.spacing.window_margin = egui::Margin::same(14);
    ctx.set_style(style);
    pal
}
