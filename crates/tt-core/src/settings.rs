use crate::storage::{StoragePaths, TransactionalFileSaver};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum ScheduleTransitionSpeed {
    Instant,
    Slow,
    #[default]
    Medium,
    Fast,
    #[serde(alias = "very_fast")]
    VeryFast,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AutomationPriority {
    #[default]
    LightSensorWithScheduleFallback,
    ScheduleOverridesLightSensor,
    ScheduleCapsLightSensor,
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
    pub sun_event: Option<String>,
    pub offset_minutes: i32,
}

impl Default for AdjustmentTimeRule {
    fn default() -> Self {
        Self {
            time: "08:00".to_string(),
            brightness: 80,
            individual_monitors: BTreeMap::new(),
            enabled: true,
            sun_event: None,
            offset_minutes: 0,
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
            curve: vec![
                (0.0, 10),
                (50.0, 35),
                (200.0, 65),
                (500.0, 85),
                (1000.0, 100),
            ],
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
    pub adjustment_time_speed: ScheduleTransitionSpeed,
    pub adjustment_time_animate: bool,
    pub wake_catchup_window_minutes: u32,
    pub automation_priority: AutomationPriority,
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
    pub tray_icon_style: String,
    pub override_taskbar_position: Option<String>,
    pub override_taskbar_gap: Option<i32>,
    pub suncalc_lat: f64,
    pub suncalc_lon: f64,
    pub udp_enabled: bool,
    pub udp_port: u16,
    pub udp_auth_token: Option<String>,
    pub allow_arbitrary_vcp: bool,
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
    pub calibration_points: BTreeMap<String, Vec<(f64, f64)>>,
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
            adjustment_time_speed: ScheduleTransitionSpeed::Medium,
            adjustment_time_animate: false,
            wake_catchup_window_minutes: 120,
            automation_priority: AutomationPriority::LightSensorWithScheduleFallback,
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
            tray_icon_style: "sun".to_string(),
            override_taskbar_position: None,
            override_taskbar_gap: None,
            suncalc_lat: 0.0,
            suncalc_lon: 0.0,
            udp_enabled: false,
            udp_port: 14715,
            udp_auth_token: None,
            allow_arbitrary_vcp: false,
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
            calibration_points: BTreeMap::new(),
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

/// Resolves the default settings file path via `StoragePaths::default_paths()`.
pub fn default_settings_path() -> PathBuf {
    StoragePaths::default_paths().settings_file()
}

/// Loads settings from `path`, falling back to `AppSettings::default()` if the file
/// is missing, unreadable, or malformed JSON.
pub fn load_settings(path: &Path) -> AppSettings {
    TransactionalFileSaver::read_object(path).unwrap_or_default()
}

/// Loads settings from the resolved default path.
pub fn load_settings_or_default() -> AppSettings {
    load_settings(&default_settings_path())
}

/// Saves settings atomically as pretty JSON using `TransactionalFileSaver`.
pub fn save_settings(path: &Path, settings: &AppSettings) -> io::Result<()> {
    TransactionalFileSaver::write_object(path, settings)
}

/// Default allowlist of benign DDC/CI VCP codes permitted over IPC/CLI when
/// `AppSettings::allow_arbitrary_vcp` is `false`:
/// - `0x10`: Luminance (brightness)
/// - `0x12`: Contrast
/// - `0x60`: Input Source
/// - `0x62`: Audio Speaker Volume
/// - `0x8D`: Audio Mute
pub const DEFAULT_ALLOWED_VCP_CODES: &[u8] = &[0x10, 0x12, 0x60, 0x62, 0x8D];

/// Returns `true` if `code` is permitted to be written via `SetVCPFeature`.
pub fn is_vcp_code_allowed(code: u8, allow_arbitrary_vcp: bool) -> bool {
    allow_arbitrary_vcp || DEFAULT_ALLOWED_VCP_CODES.contains(&code)
}
