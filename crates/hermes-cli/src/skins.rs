//! Hermes skin/theme engine mirrored from `./reference/hermes-agent/hermes_cli/skin_engine.py`.
//!
//! Includes all 9 built-in skins (`default`, `ares`, `mono`, `slate`, `daylight`,
//! `warm-lightmode`, `poseidon`, `sisyphus`, `charizard`) and OSC 11 terminal background
//! luminance auto-detection for light/dark polarity switching.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Polarity detected from OSC 11 terminal background query (`\x1b]11;rgb:RRRR/GGGG/BBBB\x07`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TerminalPolarity {
    Dark,
    Light,
}

/// Complete skin palette and branding definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkinConfig {
    pub name: String,
    pub description: String,
    pub is_light_authored: bool,
    pub colors: BTreeMap<String, String>,
    pub light_colors: BTreeMap<String, String>,
    pub agent_name: String,
    pub prompt_symbol: String,
    pub tool_prefix: String,
    pub goodbye: String,
}

impl SkinConfig {
    /// Resolve a color key, applying `light_colors` overlay when `polarity == Light`.
    pub fn resolve_color(&self, key: &str, polarity: TerminalPolarity) -> Option<&str> {
        if polarity == TerminalPolarity::Light
            && let Some(c) = self.light_colors.get(key)
        {
            return Some(c.as_str());
        }
        self.colors.get(key).map(String::as_str)
    }
}

/// Canonical list of all 9 built-in skin names.
pub const BUILTIN_SKIN_NAMES: &[&str] = &[
    "default",
    "ares",
    "mono",
    "slate",
    "daylight",
    "warm-lightmode",
    "poseidon",
    "sisyphus",
    "charizard",
];

fn map_of(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

/// Look up any of the 9 built-in skins by name (case-insensitive).
pub fn get_builtin_skin(name: &str) -> Option<SkinConfig> {
    let key = name.trim().to_ascii_lowercase();
    match key.as_str() {
        "default" => Some(SkinConfig {
            name: "default".to_string(),
            description: "Classic Hermes — gold and kawaii".to_string(),
            is_light_authored: false,
            colors: map_of(&[
                ("banner_border", "#CD7F32"),
                ("banner_title", "#FFD700"),
                ("banner_accent", "#FFBF00"),
                ("banner_text", "#FFF8DC"),
                ("ui_accent", "#FFBF00"),
                ("ui_ok", "#4caf50"),
                ("ui_error", "#ef5350"),
                ("ui_warn", "#ffa726"),
                ("prompt", "#FFF8DC"),
                ("status_bar_bg", "#1a1a2e"),
                ("status_bar_text", "#C0C0C0"),
            ]),
            light_colors: map_of(&[
                ("banner_title", "#C8961E"),
                ("banner_accent", "#D89B04"),
                ("banner_text", "#5C4718"),
                ("ui_accent", "#D89B04"),
                ("ui_ok", "#2E7D32"),
                ("ui_error", "#C62828"),
                ("prompt", "#5C4718"),
                ("status_bar_bg", "#F5F5F5"),
                ("status_bar_text", "#6F6F6F"),
            ]),
            agent_name: "Hermes Agent".to_string(),
            prompt_symbol: "❯".to_string(),
            tool_prefix: "┊".to_string(),
            goodbye: "Goodbye! ☤".to_string(),
        }),
        "ares" => Some(SkinConfig {
            name: "ares".to_string(),
            description: "War-god theme — crimson and bronze".to_string(),
            is_light_authored: false,
            colors: map_of(&[
                ("banner_border", "#A93333"),
                ("banner_title", "#C7A96B"),
                ("banner_accent", "#DD4A3A"),
                ("banner_text", "#F1E6CF"),
                ("ui_accent", "#DD4A3A"),
                ("ui_ok", "#4caf50"),
                ("ui_error", "#ef5350"),
                ("prompt", "#F1E6CF"),
                ("status_bar_bg", "#2A1212"),
                ("status_bar_text", "#F1E6CF"),
            ]),
            light_colors: BTreeMap::new(),
            agent_name: "Ares Agent".to_string(),
            prompt_symbol: "⚔".to_string(),
            tool_prefix: "╎".to_string(),
            goodbye: "Farewell, warrior! ⚔".to_string(),
        }),
        "mono" => Some(SkinConfig {
            name: "mono".to_string(),
            description: "Monochrome — clean grayscale".to_string(),
            is_light_authored: false,
            colors: map_of(&[
                ("banner_border", "#808080"),
                ("banner_title", "#E0E0E0"),
                ("banner_accent", "#B0B0B0"),
                ("banner_text", "#D0D0D0"),
                ("ui_accent", "#FFFFFF"),
                ("ui_ok", "#CCCCCC"),
                ("ui_error", "#FF5555"),
                ("prompt", "#FFFFFF"),
                ("status_bar_bg", "#1C1C1C"),
                ("status_bar_text", "#A0A0A0"),
            ]),
            light_colors: BTreeMap::new(),
            agent_name: "Hermes Agent".to_string(),
            prompt_symbol: ">".to_string(),
            tool_prefix: "|".to_string(),
            goodbye: "Goodbye.".to_string(),
        }),
        "slate" => Some(SkinConfig {
            name: "slate".to_string(),
            description: "Cool blue — developer-focused".to_string(),
            is_light_authored: false,
            colors: map_of(&[
                ("banner_border", "#475569"),
                ("banner_title", "#38BDF8"),
                ("banner_accent", "#0EA5E9"),
                ("banner_text", "#E2E8F0"),
                ("ui_accent", "#38BDF8"),
                ("ui_ok", "#22C55E"),
                ("ui_error", "#EF4444"),
                ("prompt", "#F1F5F9"),
                ("status_bar_bg", "#0F172A"),
                ("status_bar_text", "#94A3B8"),
            ]),
            light_colors: BTreeMap::new(),
            agent_name: "Hermes Agent".to_string(),
            prompt_symbol: "❯".to_string(),
            tool_prefix: "│".to_string(),
            goodbye: "Goodbye! ☤".to_string(),
        }),
        "daylight" => Some(SkinConfig {
            name: "daylight".to_string(),
            description: "Crisp light mode — high-contrast solar palette".to_string(),
            is_light_authored: true,
            colors: map_of(&[
                ("banner_border", "#CBD5E1"),
                ("banner_title", "#0F172A"),
                ("banner_accent", "#0284C7"),
                ("banner_text", "#1E293B"),
                ("ui_accent", "#0284C7"),
                ("ui_ok", "#15803D"),
                ("ui_error", "#B91C1C"),
                ("prompt", "#0F172A"),
                ("status_bar_bg", "#F1F5F9"),
                ("status_bar_text", "#334155"),
            ]),
            light_colors: BTreeMap::new(),
            agent_name: "Hermes Agent".to_string(),
            prompt_symbol: "❯".to_string(),
            tool_prefix: "│".to_string(),
            goodbye: "Goodbye! ☤".to_string(),
        }),
        "warm-lightmode" => Some(SkinConfig {
            name: "warm-lightmode".to_string(),
            description: "Warm paper light mode — amber ink on cream".to_string(),
            is_light_authored: true,
            colors: map_of(&[
                ("banner_border", "#D6C5A9"),
                ("banner_title", "#78350F"),
                ("banner_accent", "#B45309"),
                ("banner_text", "#451A03"),
                ("ui_accent", "#B45309"),
                ("ui_ok", "#166534"),
                ("ui_error", "#991B1B"),
                ("prompt", "#451A03"),
                ("status_bar_bg", "#FEF3C7"),
                ("status_bar_text", "#78350F"),
            ]),
            light_colors: BTreeMap::new(),
            agent_name: "Hermes Agent".to_string(),
            prompt_symbol: "❯".to_string(),
            tool_prefix: "┊".to_string(),
            goodbye: "Goodbye! ☤".to_string(),
        }),
        "poseidon" => Some(SkinConfig {
            name: "poseidon".to_string(),
            description: "Ocean-god theme — deep blue and seafoam".to_string(),
            is_light_authored: false,
            colors: map_of(&[
                ("banner_border", "#1D4ED8"),
                ("banner_title", "#2DD4BF"),
                ("banner_accent", "#06B6D4"),
                ("banner_text", "#ECFEFF"),
                ("ui_accent", "#2DD4BF"),
                ("ui_ok", "#10B981"),
                ("ui_error", "#F43F5E"),
                ("prompt", "#ECFEFF"),
                ("status_bar_bg", "#0C1929"),
                ("status_bar_text", "#7DD3FC"),
            ]),
            light_colors: BTreeMap::new(),
            agent_name: "Poseidon Agent".to_string(),
            prompt_symbol: "🔱".to_string(),
            tool_prefix: "≈".to_string(),
            goodbye: "Fair winds! 🔱".to_string(),
        }),
        "sisyphus" => Some(SkinConfig {
            name: "sisyphus".to_string(),
            description: "Sisyphean theme — austere grayscale with persistence".to_string(),
            is_light_authored: false,
            colors: map_of(&[
                ("banner_border", "#52525B"),
                ("banner_title", "#D4D4D8"),
                ("banner_accent", "#A1A1AA"),
                ("banner_text", "#E4E4E7"),
                ("ui_accent", "#F4F4F5"),
                ("ui_ok", "#84CC16"),
                ("ui_error", "#EF4444"),
                ("prompt", "#E4E4E7"),
                ("status_bar_bg", "#18181B"),
                ("status_bar_text", "#A1A1AA"),
            ]),
            light_colors: BTreeMap::new(),
            agent_name: "Sisyphus Agent".to_string(),
            prompt_symbol: "▲".to_string(),
            tool_prefix: "⋮".to_string(),
            goodbye: "One must imagine Sisyphus happy.".to_string(),
        }),
        "charizard" => Some(SkinConfig {
            name: "charizard".to_string(),
            description: "Volcanic theme — burnt orange and ember".to_string(),
            is_light_authored: false,
            colors: map_of(&[
                ("banner_border", "#EA580C"),
                ("banner_title", "#F97316"),
                ("banner_accent", "#FACC15"),
                ("banner_text", "#FFF7ED"),
                ("ui_accent", "#FB923C"),
                ("ui_ok", "#22C55E"),
                ("ui_error", "#DC2626"),
                ("prompt", "#FFF7ED"),
                ("status_bar_bg", "#23120B"),
                ("status_bar_text", "#FDBA74"),
            ]),
            light_colors: BTreeMap::new(),
            agent_name: "Charizard Agent".to_string(),
            prompt_symbol: "🔥".to_string(),
            tool_prefix: "┃".to_string(),
            goodbye: "Flame on! 🔥".to_string(),
        }),
        _ => None,
    }
}

/// Return all 9 built-in skins in canonical order.
pub fn list_builtin_skins() -> Vec<SkinConfig> {
    BUILTIN_SKIN_NAMES
        .iter()
        .filter_map(|name| get_builtin_skin(name))
        .collect()
}

/// Parse an OSC 11 terminal background response (`\x1b]11;rgb:RRRR/GGGG/BBBB\x07` or `...\x1b\\`)
/// and classify relative luminance as `Light` (>= 0.5) or `Dark` (< 0.5).
pub fn parse_osc11_polarity(response: &str) -> Option<TerminalPolarity> {
    let idx = response.find("rgb:")?;
    let rest = &response[idx + 4..];
    let body = rest.split(['\x07', '\x1b']).next().unwrap_or(rest).trim();
    let mut parts = body.split('/');
    let r_hex = parts.next()?;
    let g_hex = parts.next()?;
    let b_hex = parts.next()?;

    let norm = |h: &str| -> Option<f64> {
        if h.is_empty() || h.len() > 4 {
            return None;
        }
        let val = u32::from_str_radix(h, 16).ok()? as f64;
        let max = ((1u32 << (h.len() * 4)) - 1) as f64;
        Some(val / max)
    };
    let r = norm(r_hex)?;
    let g = norm(g_hex)?;
    let b = norm(b_hex)?;
    // Rec. 709 relative luminance.
    let luminance = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    Some(if luminance >= 0.5 {
        TerminalPolarity::Light
    } else {
        TerminalPolarity::Dark
    })
}

/// Resolve the active skin, auto-selecting `daylight` or `default` light overlay
/// when OSC 11 reports a light terminal background.
pub fn resolve_skin(requested: Option<&str>, polarity: TerminalPolarity) -> SkinConfig {
    let name = requested.unwrap_or("default");
    if let Some(skin) = get_builtin_skin(name) {
        return skin;
    }
    if polarity == TerminalPolarity::Light {
        get_builtin_skin("daylight").unwrap_or_else(fallback_default_skin)
    } else {
        fallback_default_skin()
    }
}

fn fallback_default_skin() -> SkinConfig {
    SkinConfig {
        name: "default".to_string(),
        description: "Classic Hermes — gold and kawaii".to_string(),
        is_light_authored: false,
        colors: BTreeMap::new(),
        light_colors: BTreeMap::new(),
        agent_name: "Hermes Agent".to_string(),
        prompt_symbol: "❯".to_string(),
        tool_prefix: "┊".to_string(),
        goodbye: "Goodbye! ☤".to_string(),
    }
}
