pub mod brightness;
pub mod monitor;
pub mod protocol;
pub mod sentinel;
pub mod settings;

pub use brightness::{
    apply_linked_delta, apply_set_all, clamp_percent, lerp_step, percent_to_raw, raw_to_percent,
    raw_to_percent_range,
};
pub use monitor::{MonitorInfo, MonitorType};
pub use protocol::{decode_json_line, encode_json_line, Event, Request, Response};
pub use sentinel::{default_sentinel_path, DdcSentinel, SentinelGuard, SentinelState};
pub use settings::{
    default_settings_path, load_settings, load_settings_or_default, save_settings, AppSettings,
    BackdropMode, ThemeMode,
};
