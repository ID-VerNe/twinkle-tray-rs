//! Pure Rust automation module for Twinkle Tray RS.
//!
//! Provides zero-tokio, low-memory implementations of:
//! - [`suncalc`]: Solar position and sunrise/sunset calculations matching `suncalc` JS.
//! - [`scheduler`]: Time-of-day brightness scheduler with solar times and LERP transitions.
//! - [`light_sensor`]: Ambient light sensor lux-to-brightness curve, hysteresis, smoothing,
//!   deterministic [`FakeLightSensor`], and Windows COM [`WindowsAmbientLightSensor`].
//! - [`power`]: Power, sleep/resume, lid state, idle tracking, and Win32 notification helpers.

pub mod light_sensor;
pub mod power;
pub mod scheduler;
pub mod suncalc;

pub use light_sensor::{
    apply_monitor_brightness_from_lux, build_curve_preview_points, build_lux_preview_points,
    evaluate_light_sensor_curve, get_brightness_from_curve, get_brightness_from_lux,
    get_brightness_from_lux_bounds, FakeLightSensor, LightSensorBackend, LightSensorConfig,
    LightSensorController, LuxCurve, LuxCurvePoint, LuxSmoother, MonitorSensorSettings,
    SensorError, SensorKind, WindowsAmbientLightSensor,
};
#[cfg(windows)]
pub use power::{
    decode_device_change, decode_power_broadcast, decode_session_change, query_fullscreen_active,
    query_idle_duration_ms, query_power_status, query_windows_location, DeviceNotificationGuard,
    MediaPlaybackMonitor, PowerNotificationGuard, SessionNotificationGuard,
};
pub use power::{
    is_fullscreen_notification_state, DeviceEvent, DisplayState, IdleDimmingAction,
    IdleDimmingController, IdleTracker, IdleTransition, LidState, LifecycleActions, LifecycleEvent,
    LifecycleState, PowerEvent, PowerSource, PowerStatus, SessionEvent, WAKE_RETRY_DELAYS_MS,
};
pub use scheduler::{
    arbitrate_automation_target, compute_transition_step, parse_time, AdjustmentEvent,
    AdjustmentSpeed, ArbitrationMode, LerpResult, LocalTimeSnapshot, ResolvedEvent,
    ScheduledAction, SchedulerConfig, TickOptions, TimeScheduler, TransitionStep,
};
pub use suncalc::{
    date_to_unix_ms, get_position, get_times, get_times_at_surface, unix_ms_to_date, SunPosition,
    SunTimeName, SunTimes,
};
