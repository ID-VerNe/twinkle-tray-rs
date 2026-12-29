use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OverlayStyle {
    #[default]
    Win11,
    Classic,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyBinding {
    pub id: String,
    pub name: String,
    pub accelerator: String,
    pub action: String,
    pub enabled: bool,
}

impl Default for HotkeyBinding {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            accelerator: String::new(),
            action: String::new(),
            enabled: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdjustmentTimeRule {
    pub time: String,
    pub brightness: u8,
    pub individual_monitors: BTreeMap<String, u8>,
    pub enabled: bool,
}

impl Default for AdjustmentTimeRule {
    fn default() -> Self {
        Self {
            time: "08:00".to_string(),
            brightness: 80,
            individual_monitors: BTreeMap::new(),
            enabled: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LightSensorConfig {
    pub enabled: bool,
    pub source: String,
    pub polling_ms: u64,
    pub min_lux: f64,
    pub max_lux: f64,
    pub min_brightness: u8,
    pub max_brightness: u8,
    pub curve: Vec<(f64, u8)>,
}

impl Default for LightSensorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            source: "windows".to_string(),
            polling_ms: 2000,
            min_lux: 0.0,
            max_lux: 1000.0,
            min_brightness: 10,
            max_brightness: 100,
            curve: vec![(0.0, 10), (50.0, 35), (200.0, 65), (500.0, 85), (1000.0, 100)],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub theme: ThemeMode,
    pub backdrop: BackdropMode,
    pub language: String,
    pub auto_launch: bool,
    pub compact_panel: bool,
    pub linked_levels: bool,
    pub check_time_at_startup: bool,
    pub check_time_at_startup_after_sleep: bool,
    pub hotkeys_break_linked_levels: bool,
    pub panel_width: u32,
    pub use_acrylic: bool,
    pub show_percentage: bool,
    pub hide_closed_lid: bool,
    pub poll_interval_ms: u64,
    pub overlay_timeout_ms: u64,
    pub overlay_style: OverlayStyle,
    pub scroll_amount: u8,
    pub hotkey_percent: u8,
    pub use_mock_monitors: bool,
    pub sleep_action: String,
    pub ddc_power_off_value: u8,
    pub enable_contrast: bool,
    pub enable_volume: bool,
    pub enable_input_switch: bool,
    pub enable_power: bool,
    pub hidden_displays: Vec<String>,
    pub disabled_ddc_displays: Vec<String>,
    pub custom_names: BTreeMap<String, String>,
    pub display_order: Vec<String>,
    pub remaps: BTreeMap<String, (u8, u8)>,
    pub sdr_as_main_slider: Vec<String>,
    pub gamma_as_main_slider: Vec<String>,
    pub extend_minimum_displays: Vec<String>,
    pub extend_minimum_breakpoints: BTreeMap<String, u8>,
    pub user_vcp_overrides: BTreeMap<String, u8>,
    pub hotkeys: Vec<HotkeyBinding>,
    pub adjustment_times: Vec<AdjustmentTimeRule>,
    pub light_sensor: LightSensorConfig,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::System,
            backdrop: BackdropMode::Mica,
            language: "system".to_string(),
            auto_launch: false,
            compact_panel: false,
            linked_levels: false,
            check_time_at_startup: true,
            check_time_at_startup_after_sleep: false,
            hotkeys_break_linked_levels: true,
            panel_width: 356,
            use_acrylic: false,
            show_percentage: true,
            hide_closed_lid: false,
            poll_interval_ms: 500,
            overlay_timeout_ms: 3000,
            overlay_style: OverlayStyle::Win11,
            scroll_amount: 2,
            hotkey_percent: 10,
            use_mock_monitors: false,
            sleep_action: "ps".to_string(),
            ddc_power_off_value: 5,
            enable_contrast: true,
            enable_volume: true,
            enable_input_switch: true,
            enable_power: true,
            hidden_displays: Vec::new(),
            disabled_ddc_displays: Vec::new(),
            custom_names: BTreeMap::new(),
            display_order: Vec::new(),
            remaps: BTreeMap::new(),
            sdr_as_main_slider: Vec::new(),
            gamma_as_main_slider: Vec::new(),
            extend_minimum_displays: Vec::new(),
            extend_minimum_breakpoints: BTreeMap::new(),
            user_vcp_overrides: BTreeMap::new(),
            hotkeys: Vec::new(),
            adjustment_times: Vec::new(),
            light_sensor: LightSensorConfig::default(),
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
