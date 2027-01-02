use crate::logging::format_utc_filename_timestamp;
use crate::storage::{StoragePaths, TransactionalFileSaver};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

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
pub enum TaskbarScrollMode {
    Off,
    #[default]
    TrayIconOnly,
    FullTaskbar,
}

impl TaskbarScrollMode {
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::TrayIconOnly => 1,
            Self::FullTaskbar => 2,
        }
    }

    pub const fn from_u8(val: u8) -> Self {
        match val {
            0 => Self::Off,
            2 => Self::FullTaskbar,
            _ => Self::TrayIconOnly,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TrayMiddleClickAction {
    #[default]
    None,
    TogglePanel,
    SleepDisplays,
    RefreshMonitors,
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
    /// Optional target monitor key (`None` = all monitors, `Some(key)` = specific monitor).
    pub target_monitor: Option<String>,
    /// Direct brightness target (`0..=100`) used by `set_brightness`.
    pub brightness_value: u8,
    /// Preset brightness levels (`0..=100`) stepped through by `cycle_brightness`.
    pub cycle_presets: Vec<u8>,
    /// Optional VCP feature code used by `set_vcp`.
    pub vcp_code: Option<u8>,
    /// Optional VCP feature value used by `set_vcp`.
    pub vcp_value: Option<u16>,
    /// Optional MCCS input source code used by `set_input`.
    pub input_code: Option<u16>,
}

impl Default for HotkeyBinding {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            accelerator: String::new(),
            action: String::new(),
            enabled: true,
            target_monitor: None,
            brightness_value: 50,
            cycle_presets: vec![25, 50, 75, 100],
            vcp_code: None,
            vcp_value: None,
            input_code: None,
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

fn default_true() -> bool {
    true
}

fn default_ac_brightness_level() -> u8 {
    80
}

fn default_battery_brightness_level() -> u8 {
    40
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub theme: ThemeMode,
    pub backdrop: BackdropMode,
    pub language: String,
    pub intro_shown: bool,
    pub auto_launch: bool,
    pub compact_panel: bool,
    pub linked_levels: bool,
    pub check_time_at_startup: bool,
    pub check_time_at_startup_after_sleep: bool,
    #[serde(default = "default_true")]
    pub disable_on_lock_screen: bool,
    pub adjustment_time_speed: ScheduleTransitionSpeed,
    pub adjustment_time_animate: bool,
    pub wake_catchup_window_minutes: u32,
    pub automation_priority: AutomationPriority,
    pub hotkeys_break_linked_levels: bool,
    pub panel_width: u32,
    pub use_acrylic: bool,
    pub hardware_rendering: bool,
    pub show_percentage: bool,
    pub hide_closed_lid: bool,
    pub poll_interval_ms: u64,
    pub overlay_timeout_ms: u64,
    pub overlay_style: OverlayStyle,
    pub disable_overlay: bool,
    pub idle_detection_enabled: bool,
    pub idle_timeout_minutes: u32,
    pub idle_brightness: u8,
    pub idle_block_fullscreen: bool,
    pub idle_block_media: bool,
    pub pause_automation_in_fullscreen: bool,
    pub scroll_amount: u8,
    pub taskbar_scroll_mode: TaskbarScrollMode,
    pub invert_scroll: bool,
    pub tray_middle_click_action: TrayMiddleClickAction,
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
    pub check_current_values: bool,
    pub apply_brightness_at_startup: bool,
    #[serde(default = "default_true")]
    pub auto_apply_brightness: bool,
    pub skip_auto_apply_displays: Vec<String>,
    pub ac_brightness_profile_enabled: bool,
    #[serde(default = "default_ac_brightness_level")]
    pub ac_brightness_level: u8,
    pub battery_brightness_profile_enabled: bool,
    #[serde(default = "default_battery_brightness_level")]
    pub battery_brightness_level: u8,
    pub hidden_displays: Vec<String>,
    pub disabled_ddc_displays: Vec<String>,
    pub custom_names: BTreeMap<String, String>,
    pub display_order: Vec<String>,
    #[serde(default = "default_true")]
    pub sort_by_windows_layout: bool,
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
            intro_shown: false,
            auto_launch: false,
            compact_panel: false,
            linked_levels: false,
            check_time_at_startup: true,
            check_time_at_startup_after_sleep: false,
            disable_on_lock_screen: true,
            adjustment_time_speed: ScheduleTransitionSpeed::Medium,
            adjustment_time_animate: false,
            wake_catchup_window_minutes: 120,
            automation_priority: AutomationPriority::LightSensorWithScheduleFallback,
            hotkeys_break_linked_levels: true,
            panel_width: 356,
            use_acrylic: false,
            hardware_rendering: false,
            show_percentage: true,
            hide_closed_lid: false,
            poll_interval_ms: 500,
            overlay_timeout_ms: 3000,
            overlay_style: OverlayStyle::Win11,
            disable_overlay: false,
            idle_detection_enabled: false,
            idle_timeout_minutes: 15,
            idle_brightness: 10,
            idle_block_fullscreen: true,
            idle_block_media: true,
            pause_automation_in_fullscreen: true,
            scroll_amount: 2,
            taskbar_scroll_mode: TaskbarScrollMode::TrayIconOnly,
            invert_scroll: false,
            tray_middle_click_action: TrayMiddleClickAction::None,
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
            check_current_values: false,
            apply_brightness_at_startup: false,
            auto_apply_brightness: true,
            skip_auto_apply_displays: Vec::new(),
            ac_brightness_profile_enabled: false,
            ac_brightness_level: default_ac_brightness_level(),
            battery_brightness_profile_enabled: false,
            battery_brightness_level: default_battery_brightness_level(),
            hidden_displays: Vec::new(),
            disabled_ddc_displays: Vec::new(),
            custom_names: BTreeMap::new(),
            display_order: Vec::new(),
            sort_by_windows_layout: true,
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

/// Outcome of loading `settings.json` with `load_settings_checked`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsLoadStatus {
    /// Settings file existed and deserialized cleanly.
    Loaded,
    /// Settings file did not exist (clean first run); defaults were returned.
    DefaultFirstRun,
    /// Settings file contained malformed JSON; a timestamped sibling backup was
    /// created and defaults were returned.
    RecoveredFromCorrupt { backup_path: PathBuf, error: String },
    /// Settings file failed to load due to an I/O error or backup creation failed
    /// (e.g., read-only directory). Defaults were returned and callers should avoid
    /// silently overwriting the existing file.
    FallbackWithError { error: String, backup_failed: bool },
}

/// Result returned by `load_settings_checked`.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsLoadResult {
    pub settings: AppSettings,
    pub status: SettingsLoadStatus,
}

impl SettingsLoadResult {
    /// Returns a user-facing warning message if loading did not succeed cleanly.
    pub fn warning_message(&self) -> Option<String> {
        match &self.status {
            SettingsLoadStatus::Loaded | SettingsLoadStatus::DefaultFirstRun => None,
            SettingsLoadStatus::RecoveredFromCorrupt { backup_path, .. } => {
                let name = backup_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("settings.json.corrupt.bak");
                Some(format!(
                    "Settings were corrupted and backed up to {name}. Defaults loaded."
                ))
            }
            SettingsLoadStatus::FallbackWithError {
                error,
                backup_failed,
            } => {
                if *backup_failed {
                    Some(format!(
                        "Settings could not be parsed or backed up ({error}). Auto-save paused."
                    ))
                } else {
                    Some(format!(
                        "Settings could not be read ({error}). Auto-save paused."
                    ))
                }
            }
        }
    }

    /// Returns `true` when callers should avoid silently overwriting `settings.json`
    /// on subsequent saves because an existing file could not be safely backed up.
    pub fn should_block_overwrite(&self) -> bool {
        matches!(self.status, SettingsLoadStatus::FallbackWithError { .. })
    }
}

/// Resolves the default settings file path via `StoragePaths::default_paths()`.
pub fn default_settings_path() -> PathBuf {
    StoragePaths::default_paths().settings_file()
}

/// Copies a corrupt settings file to a timestamped sibling backup, appending a
/// numeric counter suffix if a backup already exists in the same second.
fn quarantine_corrupt_settings_file(path: &Path) -> io::Result<PathBuf> {
    let bytes = fs::read(path)?;
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("settings.json");
    let stamp = format_utc_filename_timestamp(SystemTime::now());

    for counter in 0u32..10_000 {
        let candidate_name = if counter == 0 {
            format!("{file_name}.corrupt.{stamp}.bak")
        } else {
            format!("{file_name}.corrupt.{stamp}.{counter}.bak")
        };
        let candidate = parent.join(candidate_name);
        match OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                if let Err(err) = file
                    .write_all(&bytes)
                    .and_then(|_| file.flush())
                    .and_then(|_| file.sync_all())
                {
                    let _ = fs::remove_file(&candidate);
                    return Err(err);
                }
                return Ok(candidate);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }

    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique corrupt settings backup filename",
    ))
}

/// Parses `AppSettings` from JSON and applies migration rules for legacy configs:
/// when `sort_by_windows_layout` is omitted and `display_order` is non-empty,
/// `sort_by_windows_layout` defaults to `false` so existing custom monitor orders
/// are preserved.
pub fn parse_settings_json(raw: &str) -> Result<AppSettings, serde_json::Error> {
    let value: serde_json::Value = serde_json::from_str(raw)?;
    let has_explicit_sort_flag = value
        .as_object()
        .is_some_and(|obj| obj.contains_key("sort_by_windows_layout"));
    let mut settings: AppSettings = serde_json::from_value(value)?;
    if !has_explicit_sort_flag && !settings.display_order.is_empty() {
        settings.sort_by_windows_layout = false;
    }
    Ok(settings)
}

fn read_settings_with_migration(path: &Path) -> io::Result<AppSettings> {
    let raw = fs::read_to_string(path)?;
    parse_settings_json(&raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Loads settings from `path`, reporting status and quarantining malformed JSON
/// into a timestamped sibling backup instead of silently discarding it.
pub fn load_settings_checked(path: &Path) -> SettingsLoadResult {
    match read_settings_with_migration(path) {
        Ok(settings) => SettingsLoadResult {
            settings,
            status: SettingsLoadStatus::Loaded,
        },
        Err(err) if err.kind() == io::ErrorKind::NotFound => SettingsLoadResult {
            settings: AppSettings::default(),
            status: SettingsLoadStatus::DefaultFirstRun,
        },
        Err(err) if err.kind() == io::ErrorKind::InvalidData => {
            let err_msg = err.to_string();
            match quarantine_corrupt_settings_file(path) {
                Ok(backup_path) => SettingsLoadResult {
                    settings: AppSettings::default(),
                    status: SettingsLoadStatus::RecoveredFromCorrupt {
                        backup_path,
                        error: err_msg,
                    },
                },
                Err(backup_err) => SettingsLoadResult {
                    settings: AppSettings::default(),
                    status: SettingsLoadStatus::FallbackWithError {
                        error: format!("{err_msg}; backup failed: {backup_err}"),
                        backup_failed: true,
                    },
                },
            }
        }
        Err(err) => SettingsLoadResult {
            settings: AppSettings::default(),
            status: SettingsLoadStatus::FallbackWithError {
                error: err.to_string(),
                backup_failed: false,
            },
        },
    }
}

/// Loads settings from the resolved default path with full status reporting and
/// corrupt-file quarantine.
pub fn load_settings_checked_default() -> SettingsLoadResult {
    load_settings_checked(&default_settings_path())
}

/// Loads settings from `path`, falling back to `AppSettings::default()` if the file
/// is missing, unreadable, or malformed JSON.
pub fn load_settings(path: &Path) -> AppSettings {
    read_settings_with_migration(path).unwrap_or_default()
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

#[derive(Default)]
struct SettingsWriterState {
    pending: Option<AppSettings>,
    last_enqueued: Option<Instant>,
    shutdown: bool,
}

/// Debounced, coalescing background settings writer backed by `TransactionalFileSaver`.
///
/// Rapid calls to [`SettingsWriter::enqueue`] overwrite the in-memory pending snapshot
/// without blocking the caller on disk I/O. A dedicated background thread waits for the
/// debounce window to elapse, then atomically writes the latest snapshot outside any lock.
/// Dropping or calling [`SettingsWriter::flush_and_shutdown`] immediately flushes the
/// latest pending snapshot before joining the worker thread.
pub struct SettingsWriter {
    shared: Arc<(Mutex<SettingsWriterState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

pub type SaveResultCallback = Box<dyn Fn(Result<(), String>) + Send + 'static>;

impl SettingsWriter {
    pub fn start(path: PathBuf, debounce: Duration, on_result: Option<SaveResultCallback>) -> Self {
        let shared = Arc::new((Mutex::new(SettingsWriterState::default()), Condvar::new()));
        let worker_shared = shared.clone();
        let handle = thread::Builder::new()
            .name("tt-settings-writer".into())
            .spawn(move || {
                let (lock, cv) = &*worker_shared;
                loop {
                    let snapshot = {
                        let Ok(mut state) = lock.lock() else {
                            return;
                        };
                        loop {
                            if state.pending.is_none() {
                                if state.shutdown {
                                    return;
                                }
                                let Ok(guard) = cv.wait(state) else {
                                    return;
                                };
                                state = guard;
                                continue;
                            }

                            if !state.shutdown
                                && !debounce.is_zero()
                                && let Some(last) = state.last_enqueued
                            {
                                let elapsed = last.elapsed();
                                if elapsed < debounce {
                                    let remaining = debounce - elapsed;
                                    let Ok((guard, _)) = cv.wait_timeout(state, remaining) else {
                                        return;
                                    };
                                    state = guard;
                                    continue;
                                }
                            }

                            state.last_enqueued = None;
                            break state.pending.take();
                        }
                    };

                    if let Some(settings) = snapshot {
                        let res = save_settings(&path, &settings).map_err(|e| e.to_string());
                        if let Some(cb) = on_result.as_ref() {
                            cb(res);
                        }
                    }
                }
            })
            .ok();

        Self { shared, handle }
    }

    /// Enqueues a settings snapshot to be written asynchronously after the debounce window.
    /// Never blocks on disk I/O.
    pub fn enqueue(&self, settings: AppSettings) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut state) = lock.lock()
            && !state.shutdown
        {
            state.pending = Some(settings);
            state.last_enqueued = Some(Instant::now());
            cv.notify_one();
        }
    }

    /// Flushes any pending settings snapshot immediately and joins the background writer thread.
    pub fn flush_and_shutdown(&mut self) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut state) = lock.lock() {
            state.shutdown = true;
            cv.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SettingsWriter {
    fn drop(&mut self) {
        self.flush_and_shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn unique_test_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("tt-core-{tag}-{}-{nanos}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn hotkey_binding_legacy_json_deserializes_and_extended_fields_roundtrip() {
        let legacy = r#"{
            "id": "hk_1",
            "name": "Shortcut 1",
            "accelerator": "Ctrl+Alt+B",
            "action": "toggle_panel",
            "enabled": true
        }"#;
        let parsed: HotkeyBinding =
            serde_json::from_str(legacy).expect("legacy hotkey json should deserialize");
        assert_eq!(parsed.id, "hk_1");
        assert_eq!(parsed.name, "Shortcut 1");
        assert_eq!(parsed.accelerator, "Ctrl+Alt+B");
        assert_eq!(parsed.action, "toggle_panel");
        assert!(parsed.enabled);
        assert_eq!(parsed.target_monitor, None);
        assert_eq!(parsed.brightness_value, 50);
        assert_eq!(parsed.cycle_presets, vec![25, 50, 75, 100]);

        let extended = HotkeyBinding {
            id: "hk_2".into(),
            name: "Night Dim".into(),
            accelerator: "Ctrl+Shift+F9".into(),
            action: "set_brightness".into(),
            enabled: true,
            target_monitor: Some("DELA0B2_1".into()),
            brightness_value: 20,
            cycle_presets: vec![10, 50, 100],
            ..Default::default()
        };
        let json = serde_json::to_string(&extended).expect("serialize extended hotkey");
        let roundtrip: HotkeyBinding =
            serde_json::from_str(&json).expect("deserialize extended hotkey");
        assert_eq!(roundtrip, extended);
    }

    #[test]
    fn hardware_rendering_defaults_false_for_legacy_json_and_roundtrips() {
        let legacy = r#"{"theme":"dark","compact_panel":true}"#;
        let parsed: AppSettings = serde_json::from_str(legacy).expect("legacy json should parse");
        assert!(!parsed.hardware_rendering);
        assert_eq!(parsed.theme, ThemeMode::Dark);
        assert!(parsed.compact_panel);

        let updated = AppSettings {
            hardware_rendering: true,
            ..Default::default()
        };
        let encoded = serde_json::to_string(&updated).expect("serialize");
        let roundtrip: AppSettings = serde_json::from_str(&encoded).expect("deserialize");
        assert!(roundtrip.hardware_rendering);
    }

    #[test]
    fn settings_writer_coalesces_rapid_updates_and_flushes_on_exit() {
        let dir = unique_test_dir("settings-writer");
        let path = dir.join("settings.json");
        let write_count = Arc::new(AtomicUsize::new(0));
        let write_count_cb = write_count.clone();

        let mut writer = SettingsWriter::start(
            path.clone(),
            Duration::from_millis(80),
            Some(Box::new(move |res| {
                assert!(res.is_ok(), "settings write should succeed: {res:?}");
                write_count_cb.fetch_add(1, Ordering::SeqCst);
            })),
        );

        let start = Instant::now();
        for i in 1u8..=15 {
            let s = AppSettings {
                scroll_amount: i,
                hardware_rendering: i % 2 == 1,
                ..Default::default()
            };
            writer.enqueue(s);
        }
        // Enqueueing 15 rapid snapshots must not block on disk I/O.
        assert!(
            start.elapsed() < Duration::from_millis(50),
            "enqueue should return immediately"
        );

        // Clean flush on exit must write the latest snapshot immediately without waiting full debounce.
        writer.flush_and_shutdown();

        let saved = load_settings(&path);
        assert_eq!(saved.scroll_amount, 15);
        assert!(saved.hardware_rendering);
        assert!(
            write_count.load(Ordering::SeqCst) >= 1 && write_count.load(Ordering::SeqCst) <= 2,
            "rapid updates should coalesce instead of writing 15 times (got {})",
            write_count.load(Ordering::SeqCst)
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn intro_shown_defaults_false_for_legacy_json_and_persists() {
        assert!(!AppSettings::default().intro_shown);

        let legacy = r#"{"theme":"light","compact_panel":false}"#;
        let parsed: AppSettings = serde_json::from_str(legacy).expect("legacy json should parse");
        assert!(!parsed.intro_shown);
        assert_eq!(parsed.theme, ThemeMode::Light);

        let dir = unique_test_dir("intro-shown");
        let path = dir.join("settings.json");

        let first = load_settings_checked(&path);
        assert_eq!(first.status, SettingsLoadStatus::DefaultFirstRun);
        assert!(!first.settings.intro_shown);

        let mut updated = first.settings;
        updated.intro_shown = true;
        save_settings(&path, &updated).expect("save_settings should persist intro_shown");

        let reloaded = load_settings_checked(&path);
        assert_eq!(reloaded.status, SettingsLoadStatus::Loaded);
        assert!(reloaded.settings.intro_shown);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn disable_on_lock_screen_defaults_true_for_legacy_json_and_roundtrips() {
        assert!(AppSettings::default().disable_on_lock_screen);

        let legacy = r#"{"theme":"dark","compact_panel":true}"#;
        let parsed: AppSettings = serde_json::from_str(legacy).expect("legacy json should parse");
        assert!(parsed.disable_on_lock_screen);

        let custom = AppSettings {
            disable_on_lock_screen: false,
            ..Default::default()
        };
        let serialized = serde_json::to_string(&custom).expect("serialize settings");
        let roundtripped: AppSettings =
            serde_json::from_str(&serialized).expect("deserialize settings");
        assert!(!roundtripped.disable_on_lock_screen);
    }

    #[test]
    fn hotkey_binding_vcp_and_input_fields_default_on_legacy_json_and_roundtrip() {
        let legacy = r#"{"id":"hk1","name":"Dim","accelerator":"Ctrl+Alt+1","action":"set_brightness","enabled":true,"brightness_value":30}"#;
        let parsed: HotkeyBinding =
            serde_json::from_str(legacy).expect("legacy HotkeyBinding should deserialize");
        assert_eq!(parsed.vcp_code, None);
        assert_eq!(parsed.vcp_value, None);
        assert_eq!(parsed.input_code, None);

        let extended = HotkeyBinding {
            id: "hk2".into(),
            name: "Switch HDMI".into(),
            accelerator: "Ctrl+Alt+H".into(),
            action: "set_vcp".into(),
            enabled: true,
            target_monitor: Some("__active__".into()),
            brightness_value: 50,
            cycle_presets: vec![25, 50, 75, 100],
            vcp_code: Some(0x12),
            vcp_value: Some(80),
            input_code: Some(0x11),
        };
        let json = serde_json::to_string(&extended).expect("serialize HotkeyBinding");
        let roundtripped: HotkeyBinding =
            serde_json::from_str(&json).expect("deserialize HotkeyBinding");
        assert_eq!(roundtripped, extended);
    }

    #[test]
    fn idle_fullscreen_media_and_overlay_settings_default_and_roundtrip() {
        let defaults = AppSettings::default();
        assert!(!defaults.idle_detection_enabled);
        assert_eq!(defaults.idle_timeout_minutes, 15);
        assert_eq!(defaults.idle_brightness, 10);
        assert!(defaults.idle_block_fullscreen);
        assert!(defaults.idle_block_media);
        assert!(defaults.pause_automation_in_fullscreen);
        assert!(!defaults.disable_overlay);

        let legacy = r#"{"theme":"dark","overlay_timeout_ms":2000}"#;
        let parsed: AppSettings = serde_json::from_str(legacy).expect("legacy json should parse");
        assert!(!parsed.idle_detection_enabled);
        assert_eq!(parsed.idle_timeout_minutes, 15);
        assert_eq!(parsed.idle_brightness, 10);
        assert!(parsed.idle_block_fullscreen);
        assert!(parsed.idle_block_media);
        assert!(parsed.pause_automation_in_fullscreen);
        assert!(!parsed.disable_overlay);

        let custom = AppSettings {
            idle_detection_enabled: true,
            idle_timeout_minutes: 5,
            idle_brightness: 20,
            idle_block_fullscreen: false,
            idle_block_media: false,
            pause_automation_in_fullscreen: false,
            disable_overlay: true,
            ..Default::default()
        };
        let json = serde_json::to_string(&custom).expect("serialize settings");
        let roundtripped: AppSettings = serde_json::from_str(&json).expect("deserialize settings");
        assert!(roundtripped.idle_detection_enabled);
        assert_eq!(roundtripped.idle_timeout_minutes, 5);
        assert_eq!(roundtripped.idle_brightness, 20);
        assert!(!roundtripped.idle_block_fullscreen);
        assert!(!roundtripped.idle_block_media);
        assert!(!roundtripped.pause_automation_in_fullscreen);
        assert!(roundtripped.disable_overlay);
    }
}
