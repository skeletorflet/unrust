//! Persistent GUI settings, stored as JSON under `%APPDATA%\unrust\settings.json`.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

fn default_true() -> bool {
    true
}

fn default_en() -> String {
    "en".to_string()
}

/// User settings for the GUI. Unknown/missing fields fall back to defaults so
/// a hand-edited or older settings file never breaks startup.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Settings {
    /// `Some(true)` = dark theme, `Some(false)` = light theme,
    /// `None` = no explicit choice yet (GUI defaults to dark).
    #[serde(default)]
    pub theme_dark: Option<bool>,
    /// Check for a newer release on startup.
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
    /// UI language: `"en"` or `"es"`.
    #[serde(default = "default_en")]
    pub language: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme_dark: None,
            auto_check_updates: true,
            language: default_en(),
        }
    }
}

impl Settings {
    /// `%APPDATA%\unrust\settings.json`, or `None` when APPDATA is unset.
    pub fn settings_path() -> Option<PathBuf> {
        let appdata = std::env::var_os("APPDATA")?;
        if appdata.is_empty() {
            return None;
        }
        Some(PathBuf::from(appdata).join("unrust").join("settings.json"))
    }

    /// Load settings from disk; any problem (missing file, bad JSON) yields
    /// defaults rather than an error.
    pub fn load() -> Self {
        let mut settings = match Self::settings_path() {
            Some(path) => std::fs::read_to_string(&path)
                .ok()
                .and_then(|text| serde_json::from_str::<Settings>(&text).ok())
                .unwrap_or_default(),
            None => Settings::default(),
        };
        if settings.language != "en" && settings.language != "es" {
            settings.language = default_en();
        }
        settings
    }

    /// Save settings to disk, creating the settings directory if needed.
    /// Errors are ignored: failing to persist preferences must not break the GUI.
    pub fn save(&self) {
        let Some(path) = Self::settings_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(&path, text);
        }
    }
}
