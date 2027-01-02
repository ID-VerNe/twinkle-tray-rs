//! Tray icon tooltip percentage calculation matching Twinkle Tray's `tests/tray-percentage.test.cjs`.

use crate::brightness::{effective_level, is_controllable_brightness_monitor};
use crate::monitor::MonitorInfo;
use crate::settings::AppSettings;

/// Computes whether a monitor is currently visible and controllable for tray percentage averaging.
pub fn is_visible_brightness_monitor(monitor: &MonitorInfo, settings: &AppSettings) -> bool {
    if !is_controllable_brightness_monitor(monitor, settings) {
        return false;
    }
    if settings
        .hidden_displays
        .iter()
        .any(|h| h == &monitor.id || h == &monitor.key)
    {
        return false;
    }
    true
}

/// Returns the rounded average brightness across visible monitors, or `None` if none exist.
pub fn average_tray_brightness(monitors: &[MonitorInfo], settings: &AppSettings) -> Option<u8> {
    let mut sum: u32 = 0;
    let mut count: u32 = 0;
    for m in monitors {
        if !is_visible_brightness_monitor(m, settings) {
            continue;
        }
        let level = effective_level(m, settings);
        sum += level.min(100) as u32;
        count += 1;
    }
    if count == 0 {
        None
    } else {
        Some(((sum as f64) / (count as f64)).round().clamp(0.0, 100.0) as u8)
    }
}

/// Returns true when the monitor is opted into using gamma brightness as its main slider
/// and HDR is not currently active.
pub fn uses_gamma_slider(monitor: &MonitorInfo, settings: &AppSettings) -> bool {
    !monitor.is_hdr
        && monitor.gamma_brightness.is_some()
        && settings
            .gamma_as_main_slider
            .iter()
            .any(|k| k == &monitor.id || k == &monitor.key)
}

/// Formats the system tray tooltip text (e.g. `"Twinkle Tray (54%)"` or `"Twinkle Tray"`).
pub fn format_tray_tooltip(
    monitors: &[MonitorInfo],
    settings: &AppSettings,
    is_dev: bool,
) -> String {
    let base = if is_dev {
        "Twinkle Tray (Dev)"
    } else {
        "Twinkle Tray"
    };
    match average_tray_brightness(monitors, settings) {
        Some(pct) => format!("{base} ({pct}%)"),
        None => base.to_string(),
    }
}
