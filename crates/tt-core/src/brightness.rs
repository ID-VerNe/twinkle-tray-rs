use crate::monitor::MonitorInfo;
use crate::settings::AppSettings;

/// Minimum software/gamma brightness percentage (`SOFTWARE_BRIGHTNESS_MIN`).
pub const SOFTWARE_BRIGHTNESS_MIN: u8 = 20;

/// Clamps a signed integer brightness value to `0..=100`.
pub fn clamp_percent(value: i32) -> u8 {
    value.clamp(0, 100) as u8
}

/// Converts a raw brightness value (`0..=max`) into a rounded percentage (`0..=100`).
///
/// Matches Twinkle Tray's behavior (#903): if `max == 0`, it defaults to `100`.
pub fn raw_to_percent(raw: u32, max: u32) -> u8 {
    let effective_max = if max == 0 { 100 } else { max };
    let ratio = (raw as f64 / effective_max as f64) * 100.0;
    ratio.round().clamp(0.0, 100.0) as u8
}

/// Converts a raw brightness value within `[min, max]` into a rounded percentage (`0..=100`).
pub fn raw_to_percent_range(raw: u32, min: u32, max: u32) -> u8 {
    let effective_max = if max == 0 { 100 } else { max };
    if effective_max <= min {
        return clamp_percent(raw as i32);
    }
    let clamped = raw.clamp(min, effective_max);
    let ratio = ((clamped - min) as f64 / (effective_max - min) as f64) * 100.0;
    ratio.round().clamp(0.0, 100.0) as u8
}

/// Converts a percentage (`0..=100`) into a raw brightness value within `[min, max]`.
///
/// If `max == 0`, it defaults to `100`.
pub fn percent_to_raw(percent: u8, min: u32, max: u32) -> u32 {
    let effective_max = if max == 0 { 100 } else { max };
    if effective_max <= min {
        return min;
    }
    let p = percent.min(100) as f64 / 100.0;
    let raw = min as f64 + p * (effective_max - min) as f64;
    raw.round().clamp(min as f64, effective_max as f64) as u32
}

/// Converts HDR SDR white level percentage (`0..=100`) to nits (`80.0..=480.0`).
pub fn percent_to_sdr_nits(percent: u8) -> f32 {
    (percent.min(100) as f32 * 0.01 * 400.0) + 80.0
}

/// Converts HDR SDR white level nits (`80.0..=480.0`) to percentage (`0..=100`).
pub fn sdr_nits_to_percent(nits: f32) -> u8 {
    (((nits - 80.0) / 400.0) * 100.0).round().clamp(0.0, 100.0) as u8
}

/// Clamps software/gamma brightness percentage to `[20, 100]`.
pub fn clamp_software_brightness(percent: i32) -> u8 {
    percent.clamp(SOFTWARE_BRIGHTNESS_MIN as i32, 100) as u8
}

/// Computes brightness updates for a delta step across monitors.
///
/// Matches Twinkle Tray's linked-brightness rules:
/// - Disabled monitors are skipped and never supply the reference level.
/// - When `linked == true`, the first enabled monitor supplies the reference level;
///   every enabled monitor moves to `clamp(reference + delta, 0, 100)`.
/// - When `linked == false`, each enabled monitor shifts individually by `delta`.
pub fn apply_linked_delta(
    monitors: &[MonitorInfo],
    delta: i32,
    linked: bool,
) -> Vec<(String, u8)> {
    let enabled: Vec<&MonitorInfo> = monitors.iter().filter(|m| !m.disabled).collect();
    if enabled.is_empty() {
        return Vec::new();
    }

    if linked {
        let reference = enabled[0].brightness as i32;
        let target = clamp_percent(reference + delta);
        enabled
            .into_iter()
            .map(|m| (m.id.clone(), target))
            .collect()
    } else {
        enabled
            .into_iter()
            .map(|m| (m.id.clone(), clamp_percent(m.brightness as i32 + delta)))
            .collect()
    }
}

fn is_hidden(monitor: &MonitorInfo, settings: &AppSettings) -> bool {
    settings
        .hidden_displays
        .iter()
        .any(|h| h == &monitor.id || h == &monitor.key)
}

fn uses_sdr_slider(monitor: &MonitorInfo, settings: &AppSettings) -> bool {
    monitor.is_hdr
        && settings
            .sdr_as_main_slider
            .iter()
            .any(|k| k == &monitor.id || k == &monitor.key)
}

fn effective_level(monitor: &MonitorInfo, settings: &AppSettings) -> u8 {
    if uses_sdr_slider(monitor, settings) {
        monitor
            .sdr_white_level_nits
            .map(sdr_nits_to_percent)
            .unwrap_or(monitor.brightness)
    } else {
        monitor.brightness
    }
}

/// Computes brightness updates honoring hidden displays, HDR SDR-slider opt-ins,
/// and linked-level invariants (including keeping all displays linked at `0%`).
pub fn apply_linked_delta_with_settings(
    monitors: &[MonitorInfo],
    settings: &AppSettings,
    delta: i32,
    linked: bool,
) -> Vec<(String, u8)> {
    let visible: Vec<&MonitorInfo> = monitors
        .iter()
        .filter(|m| !m.disabled && !is_hidden(m, settings))
        .collect();
    if visible.is_empty() {
        return Vec::new();
    }

    if linked {
        let reference = effective_level(visible[0], settings) as i32;
        let target = clamp_percent(reference + delta);
        visible
            .into_iter()
            .map(|m| (m.id.clone(), target))
            .collect()
    } else {
        visible
            .into_iter()
            .map(|m| {
                let current = effective_level(m, settings) as i32;
                (m.id.clone(), clamp_percent(current + delta))
            })
            .collect()
    }
}

/// Computes brightness updates setting all enabled monitors to `target` (clamped `0..=100`).
pub fn apply_set_all(monitors: &[MonitorInfo], target: u8) -> Vec<(String, u8)> {
    let clamped = target.min(100);
    monitors
        .iter()
        .filter(|m| !m.disabled)
        .map(|m| (m.id.clone(), clamped))
        .collect()
}

/// Advances `current` toward `target` by `alpha` (clamped to `0.0..=1.0`),
/// snapping directly to `target` when within `0.1`.
pub fn lerp_step(current: f32, target: f32, alpha: f32) -> f32 {
    let a = alpha.clamp(0.0, 1.0);
    let next = current + (target - current) * a;
    if (next - target).abs() < 0.1 {
        target
    } else {
        next
    }
}
