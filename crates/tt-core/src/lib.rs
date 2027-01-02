pub mod brightness;
pub mod known_displays;
pub mod logging;
pub mod monitor;
pub mod protocol;
pub mod sentinel;
pub mod settings;
pub mod storage;
pub mod tray_percentage;
pub mod volume_values;
pub mod wide;

pub use brightness::{
    apply_linked_delta, apply_linked_delta_with_anchor, apply_linked_delta_with_settings,
    apply_set_all, clamp_percent, clamp_software_brightness, effective_level, get_calibrated_value,
    hardware_to_ui_brightness, is_controllable_brightness_monitor, lerp_step,
    merge_extended_minimum, percent_to_raw, percent_to_sdr_nits, raw_to_percent,
    raw_to_percent_range, remap_from_hardware, remap_to_hardware, resolve_calibration_points,
    resolve_extended_minimum_breakpoint, resolve_remap, sdr_nits_to_percent, set_monitor_remap,
    split_extended_minimum, ui_to_hardware_targets, uses_gamma_main_slider, uses_sdr_slider,
    EXTENDED_MINIMUM_BREAKPOINT_DEFAULT, EXTENDED_MINIMUM_BREAKPOINT_MAX, SOFTWARE_BRIGHTNESS_MIN,
};
pub use known_displays::{
    default_known_displays_path, known_display_key, load_known_displays, lookup_known_brightness,
    save_known_displays, KnownDisplaysWriter,
};
pub use logging::{default_logger, format_utc_timestamp, RotatingLogger, DEFAULT_MAX_LOG_BYTES};
pub use monitor::{
    drag_slot_to_target_index, move_monitor_to_index, sort_monitors_by_display_order,
    sort_monitors_by_spatial_position, sort_monitors_for_settings,
    update_display_order_preserving_disconnected, InputSource, MonitorInfo, MonitorType,
};
pub use protocol::{
    decode_json_line, encode_json_line, BrightnessChannel, Event, Request, Response, WorkerConfig,
    WorkerMessage,
};
pub use sentinel::{
    default_quarantine_path, default_sentinel_path, DdcQuarantine, DdcSentinel, QuarantineEntry,
    SentinelGuard, SentinelState,
};
pub use settings::{
    default_settings_path, is_vcp_code_allowed, load_settings, load_settings_checked,
    load_settings_checked_default, load_settings_or_default, parse_settings_json, save_settings,
    AdjustmentTimeRule, AppSettings, AutomationPriority, BackdropMode, HotkeyBinding,
    LightSensorConfig, OverlayStyle, ScheduleTransitionSpeed, SettingsLoadResult,
    SettingsLoadStatus, SettingsWriter, TaskbarScrollMode, ThemeMode, TrayMiddleClickAction,
    DEFAULT_ALLOWED_VCP_CODES,
};
pub use storage::{StoragePaths, TransactionalFileSaver};
pub use tray_percentage::{
    average_tray_brightness, format_tray_tooltip, is_visible_brightness_monitor, uses_gamma_slider,
};
pub use volume_values::{get_volume_maximum, scale_volume, unscale_volume};
pub use wide::{to_wide_null, write_wide_null};
