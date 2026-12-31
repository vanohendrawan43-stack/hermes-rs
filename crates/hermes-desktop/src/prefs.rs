//! Persistent desktop preferences (`desktop_prefs.json`) — headless-safe.

use std::path::{Path, PathBuf};

use hermes_memory::fs_utils::atomic_write_text;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Light,
    Dark,
}

impl ThemeMode {
    pub fn toggle(self) -> Self {
        match self {
            Self::Light => Self::Dark,
            Self::Dark => Self::Light,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopPrefs {
    #[serde(default)]
    pub theme: ThemeMode,
    #[serde(default = "default_profile_name")]
    pub last_profile: String,
    #[serde(default = "default_window_width")]
    pub window_width: f32,
    #[serde(default = "default_window_height")]
    pub window_height: f32,
}

fn default_profile_name() -> String {
    "default".to_string()
}
fn default_window_width() -> f32 {
    1320.0
}
fn default_window_height() -> f32 {
    840.0
}

impl Default for DesktopPrefs {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Light,
            last_profile: default_profile_name(),
            window_width: default_window_width(),
            window_height: default_window_height(),
        }
    }
}

impl DesktopPrefs {
    pub fn prefs_path(hermes_root: &Path) -> PathBuf {
        hermes_root.join("desktop_prefs.json")
    }

    pub fn load(hermes_root: &Path) -> Self {
        let path = Self::prefs_path(hermes_root);
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        let clean = raw.strip_prefix('\u{FEFF}').unwrap_or(&raw);
        serde_json::from_str(clean).unwrap_or_default()
    }

    pub fn save(&self, hermes_root: &Path) -> Result<(), String> {
        let path = Self::prefs_path(hermes_root);
        let payload = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        atomic_write_text(&path, &payload, ".prefs.").map_err(|e| e.to_string())
    }
}
