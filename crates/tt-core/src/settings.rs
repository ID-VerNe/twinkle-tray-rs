use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    System,
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BackdropMode {
    #[default]
    Mica,
    Acrylic,
    Solid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub theme: ThemeMode,
    pub backdrop: BackdropMode,
    pub linked_levels: bool,
    pub check_time_at_startup: bool,
    pub panel_width: u32,
    pub use_acrylic: bool,
    pub show_percentage: bool,
    pub hide_closed_lid: bool,
    pub poll_interval_ms: u64,
    pub overlay_timeout_ms: u64,
    pub scroll_amount: u8,
    pub hotkey_percent: u8,
    pub use_mock_monitors: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::System,
            backdrop: BackdropMode::Mica,
            linked_levels: false,
            check_time_at_startup: true,
            panel_width: 356,
            use_acrylic: false,
            show_percentage: true,
            hide_closed_lid: false,
            poll_interval_ms: 500,
            overlay_timeout_ms: 3000,
            scroll_amount: 2,
            hotkey_percent: 10,
            use_mock_monitors: false,
        }
    }
}

/// Resolves the default settings file path.
///
/// Prefers portable mode (`<exe_dir>/config/settings.json`) if the `config/` directory
/// exists beside the executable; otherwise uses `%APPDATA%\twinkle-tray-rs\settings.json`.
pub fn default_settings_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let portable_dir = dir.join("config");
            if portable_dir.is_dir() {
                return portable_dir.join("settings.json");
            }
        }
    }

    if let Some(appdata) = std::env::var_os("APPDATA") {
        return PathBuf::from(appdata)
            .join("twinkle-tray-rs")
            .join("settings.json");
    }

    PathBuf::from("settings.json")
}

/// Loads settings from `path`, falling back to `AppSettings::default()` if the file
/// is missing, unreadable, or malformed JSON.
pub fn load_settings(path: &Path) -> AppSettings {
    let Ok(raw) = fs::read_to_string(path) else {
        return AppSettings::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

/// Loads settings from the resolved default path.
pub fn load_settings_or_default() -> AppSettings {
    load_settings(&default_settings_path())
}

/// Saves settings as pretty JSON, creating parent directories if needed.
pub fn save_settings(path: &Path, settings: &AppSettings) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let json = serde_json::to_string_pretty(settings)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    fs::write(path, json)
}
