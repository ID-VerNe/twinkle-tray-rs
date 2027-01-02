use crate::monitor::MonitorInfo;
use crate::settings::AppSettings;

/// Minimum software/gamma brightness percentage (`SOFTWARE_BRIGHTNESS_MIN`).
pub const SOFTWARE_BRIGHTNESS_MIN: u8 = 20;

/// Default breakpoint for extended minimum brightness (`EXTENDED_MINIMUM_BREAKPOINT_DEFAULT`).
pub const EXTENDED_MINIMUM_BREAKPOINT_DEFAULT: u8 = 20;

/// Maximum allowed breakpoint for extended minimum brightness (`EXTENDED_MINIMUM_BREAKPOINT_MAX`).
pub const EXTENDED_MINIMUM_BREAKPOINT_MAX: u8 = 90;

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
pub fn apply_linked_delta(monitors: &[MonitorInfo], delta: i32, linked: bool) -> Vec<(String, u8)> {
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

pub fn uses_sdr_slider(monitor: &MonitorInfo, settings: &AppSettings) -> bool {
    monitor.is_hdr
        && settings
            .sdr_as_main_slider
            .iter()
            .any(|k| k == &monitor.id || k == &monitor.key)
}

/// Returns `true` when `monitor` is configured to use software gamma as its main slider
/// and HDR is not currently active.
pub fn uses_gamma_main_slider(monitor: &MonitorInfo, settings: &AppSettings) -> bool {
    !monitor.is_hdr
        && settings
            .gamma_as_main_slider
            .iter()
            .any(|k| k == &monitor.id || k == &monitor.key)
}

/// Returns `true` when `monitor` can be controlled via hardware brightness, active HDR SDR
/// main slider, or active non-HDR Gamma main slider (even if hardware DDC is disabled).
pub fn is_controllable_brightness_monitor(monitor: &MonitorInfo, settings: &AppSettings) -> bool {
    !monitor.disabled
        || uses_sdr_slider(monitor, settings)
        || uses_gamma_main_slider(monitor, settings)
}

/// Returns the effective brightness level (`0..=100`) for a monitor, accounting
/// for HDR monitors configured with `sdr_as_main_slider` and non-HDR monitors
/// configured with `gamma_as_main_slider`.
pub fn effective_level(monitor: &MonitorInfo, settings: &AppSettings) -> u8 {
    if uses_sdr_slider(monitor, settings) {
        monitor
            .sdr_white_level_nits
            .map(sdr_nits_to_percent)
            .unwrap_or(monitor.brightness)
    } else if uses_gamma_main_slider(monitor, settings) {
        monitor.gamma_brightness.unwrap_or(monitor.brightness)
    } else {
        monitor.brightness
    }
}

/// Computes brightness updates honoring hidden displays, HDR SDR-slider and Gamma
/// main-slider opt-ins (including DDC-disabled displays), linked-level invariants,
/// and an optional anchor monitor ID.
///
/// When `linked == true`, the reference level is taken from the visible monitor
/// matching `anchor_id` (falling back to `visible[0]` when `anchor_id` is `None`
/// or not among the visible monitors).
pub fn apply_linked_delta_with_anchor(
    monitors: &[MonitorInfo],
    settings: &AppSettings,
    delta: i32,
    linked: bool,
    anchor_id: Option<&str>,
) -> Vec<(String, u8)> {
    let visible: Vec<&MonitorInfo> = monitors
        .iter()
        .filter(|m| is_controllable_brightness_monitor(m, settings) && !is_hidden(m, settings))
        .collect();
    if visible.is_empty() {
        return Vec::new();
    }

    if linked {
        let anchor = anchor_id
            .and_then(|id| visible.iter().copied().find(|m| m.id == id))
            .unwrap_or(visible[0]);
        let reference = effective_level(anchor, settings) as i32;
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

/// Computes brightness updates honoring hidden displays, HDR SDR-slider opt-ins,
/// and linked-level invariants (including keeping all displays linked at `0%`).
pub fn apply_linked_delta_with_settings(
    monitors: &[MonitorInfo],
    settings: &AppSettings,
    delta: i32,
    linked: bool,
) -> Vec<(String, u8)> {
    apply_linked_delta_with_anchor(monitors, settings, delta, linked, None)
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

/// Resolves the configured `(min, max)` brightness remap for a monitor.
///
/// Lookup order: `monitor.id`, then `monitor.key`, then `monitor.name`.
/// Clamps `min <= max` within `0..=100`, defaulting to `(0, 100)`.
pub fn resolve_remap(settings: &AppSettings, monitor: &MonitorInfo) -> (u8, u8) {
    let raw = settings
        .remaps
        .get(&monitor.id)
        .or_else(|| settings.remaps.get(&monitor.key))
        .or_else(|| settings.remaps.get(&monitor.name));
    match raw {
        Some(&(min, max)) => {
            let min_c = min.min(100);
            let max_c = max.min(100).max(min_c);
            (min_c, max_c)
        }
        None => (0, 100),
    }
}

/// Sets or clears a monitor's `(min, max)` brightness remap in `settings`.
///
/// Clamps `min <= max <= 100`. Removes the entry if the normalized range is `(0, 100)`.
pub fn set_monitor_remap(settings: &mut AppSettings, monitor_key: &str, min: u8, max: u8) {
    let min_c = min.min(100);
    let max_c = max.min(100).max(min_c);
    if min_c == 0 && max_c == 100 {
        settings.remaps.remove(monitor_key);
    } else {
        settings
            .remaps
            .insert(monitor_key.to_string(), (min_c, max_c));
    }
}

/// Resolves configured calibration curve control points for a monitor.
///
/// Lookup order: `monitor.id`, then `monitor.key`, then `monitor.name`.
/// Returns `None` if no entry exists or if the configured slice is empty.
pub fn resolve_calibration_points<'a>(
    settings: &'a AppSettings,
    monitor: &MonitorInfo,
) -> Option<&'a [(f64, f64)]> {
    let pts = settings
        .calibration_points
        .get(&monitor.id)
        .or_else(|| settings.calibration_points.get(&monitor.key))
        .or_else(|| settings.calibration_points.get(&monitor.name))?;
    if pts.is_empty() {
        None
    } else {
        Some(pts.as_slice())
    }
}

/// Maps a UI brightness percentage (`0..=100`) to a hardware percentage within `[min, max]`.
pub fn remap_to_hardware(ui_percent: u8, min: u8, max: u8) -> u8 {
    let min_c = min.min(100) as f64;
    let max_c = max.min(100).max(min.min(100)) as f64;
    let ui = ui_percent.min(100) as f64;
    (min_c + (ui / 100.0) * (max_c - min_c))
        .round()
        .clamp(min_c, max_c) as u8
}

/// Maps a hardware brightness percentage within `[min, max]` back to UI percentage (`0..=100`).
///
/// If `max <= min`, returns `0` when `hw_percent < min` and `100` otherwise.
pub fn remap_from_hardware(hw_percent: u8, min: u8, max: u8) -> u8 {
    let min_c = min.min(100);
    let max_c = max.min(100);
    if max_c <= min_c {
        return if hw_percent < min_c { 0 } else { 100 };
    }
    let hw = hw_percent.clamp(min_c, max_c) as f64;
    (((hw - min_c as f64) / (max_c as f64 - min_c as f64)) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8
}

#[inline]
fn is_normalized_curve(points: &[(f64, f64)]) -> bool {
    if points.len() < 2 {
        return false;
    }
    let mut prev_x: Option<f64> = None;
    for &(x, y) in points {
        if !x.is_finite()
            || !y.is_finite()
            || !(0.0..=100.0).contains(&x)
            || !(0.0..=100.0).contains(&y)
        {
            return false;
        }
        if let Some(px) = prev_x
            && px.total_cmp(&x) == std::cmp::Ordering::Greater
        {
            return false;
        }
        prev_x = Some(x);
    }
    points[0].0 == 0.0 && points[points.len() - 1].0 == 100.0
}

fn interpolate_curve(target: f64, curve: &[(f64, f64)], reverse: bool) -> f64 {
    if reverse {
        for w in curve.windows(2) {
            let (x0, y0) = w[0];
            let (x1, y1) = w[1];
            if (y1 - y0).abs() < f64::EPSILON && (target - y0).abs() < f64::EPSILON {
                return ((x0 + x1) * 0.5).clamp(0.0, 100.0);
            }
        }
        for w in curve.windows(2) {
            let (x0, y0) = w[0];
            let (x1, y1) = w[1];
            let lo = y0.min(y1);
            let hi = y0.max(y1);
            if target >= lo && target <= hi && (y1 - y0).abs() >= f64::EPSILON {
                let t = (target - y0) / (y1 - y0);
                return (x0 + t * (x1 - x0)).clamp(0.0, 100.0);
            }
        }
    } else {
        for w in curve.windows(2) {
            let (x0, y0) = w[0];
            let (x1, y1) = w[1];
            if target >= x0 && target <= x1 {
                if (x1 - x0).abs() < f64::EPSILON {
                    return y1;
                }
                let t = (target - x0) / (x1 - x0);
                return (y0 + t * (y1 - y0)).clamp(0.0, 100.0);
            }
        }
    }

    target
}

/// Applies piecewise-linear calibration curve interpolation matching Twinkle Tray's `Utils.getCalibratedValue`.
///
/// - Clamps `val` to `[0.0, 100.0]`.
/// - Inserts `(0.0, 0.0)` and `(100.0, 100.0)` if absent.
/// - Sorts control points by input (`p.0`).
/// - When `reverse` is `false`, maps input -> output; when `true`, maps output -> input
///   (returning the midpoint input if a segment has equal outputs).
pub fn get_calibrated_value(val: f64, points: &[(f64, f64)], reverse: bool) -> f64 {
    let target = val.clamp(0.0, 100.0);
    if points.is_empty() {
        return target;
    }
    if is_normalized_curve(points) {
        return interpolate_curve(target, points, reverse);
    }

    let mut curve: Vec<(f64, f64)> = points
        .iter()
        .copied()
        .filter(|(x, y)| x.is_finite() && y.is_finite())
        .map(|(x, y)| (x.clamp(0.0, 100.0), y.clamp(0.0, 100.0)))
        .collect();

    if !curve.iter().any(|(x, _)| *x == 0.0) {
        curve.push((0.0, 0.0));
    }
    if !curve.iter().any(|(x, _)| *x == 100.0) {
        curve.push((100.0, 100.0));
    }
    curve.sort_by(|a, b| a.0.total_cmp(&b.0));

    interpolate_curve(target, &curve, reverse)
}

/// Splits a UI brightness percentage across hardware brightness and software gamma
/// for extended minimum brightness mode.
///
/// Returns `(hw_brightness_pct, gamma_pct)`:
/// - Above or at `breakpoint`: scales `hw` from `breakpoint..=100` to `0..=100`, `gamma = 100`.
/// - Below `breakpoint`: `hw = 0`, scales `gamma` from `0..=breakpoint` to `20..=100`.
pub fn split_extended_minimum(ui_percent: u8, breakpoint: u8) -> (u8, u8) {
    let ui = ui_percent.min(100) as f64;
    let bp = breakpoint.clamp(1, EXTENDED_MINIMUM_BREAKPOINT_MAX) as f64;
    if ui >= bp {
        let hw = (((ui - bp) / (100.0 - bp)) * 100.0)
            .round()
            .clamp(0.0, 100.0) as u8;
        (hw, 100)
    } else {
        let min_g = SOFTWARE_BRIGHTNESS_MIN as f64;
        let gamma = (min_g + (ui / bp) * (100.0 - min_g))
            .round()
            .clamp(min_g, 100.0) as u8;
        (0, gamma)
    }
}

/// Inverse of [`split_extended_minimum`]: reconstructs the pre-split brightness percentage
/// (`0..=100`) from hardware brightness percentage and software gamma percentage.
pub fn merge_extended_minimum(hw_percent: u8, gamma_percent: u8, breakpoint: u8) -> u8 {
    let bp = breakpoint.clamp(1, EXTENDED_MINIMUM_BREAKPOINT_MAX) as f64;
    if gamma_percent < 100 {
        let min_g = SOFTWARE_BRIGHTNESS_MIN as f64;
        let g = gamma_percent.clamp(SOFTWARE_BRIGHTNESS_MIN, 100) as f64;
        (((g - min_g) / (100.0 - min_g)) * bp)
            .round()
            .clamp(0.0, bp) as u8
    } else {
        let hw = hw_percent.min(100) as f64;
        (bp + (hw / 100.0) * (100.0 - bp)).round().clamp(bp, 100.0) as u8
    }
}

/// Resolves the active extended-minimum breakpoint (`1..=90`) for `monitor`,
/// returning `None` if extended minimum brightness is not enabled for `monitor`.
pub fn resolve_extended_minimum_breakpoint(
    settings: &AppSettings,
    monitor: &MonitorInfo,
) -> Option<u8> {
    let enabled = settings
        .extend_minimum_displays
        .iter()
        .any(|k| k == &monitor.key || k == &monitor.id);
    if !enabled {
        return None;
    }
    let bp = settings
        .extend_minimum_breakpoints
        .get(&monitor.key)
        .or_else(|| settings.extend_minimum_breakpoints.get(&monitor.id))
        .copied()
        .unwrap_or(EXTENDED_MINIMUM_BREAKPOINT_DEFAULT);
    Some(bp.clamp(1, EXTENDED_MINIMUM_BREAKPOINT_MAX))
}

/// Forward brightness codec: maps a UI slider percentage (`0..=100`) to
/// `(hardware_percent, optional_gamma_percent)` by applying:
/// 1. forward calibration curve (`get_calibrated_value(..., false)`),
/// 2. extended-minimum split (if enabled),
/// 3. hardware range remap (`remap_to_hardware`).
pub fn ui_to_hardware_targets(
    settings: &AppSettings,
    monitor: &MonitorInfo,
    ui_percent: u8,
) -> (u8, Option<u8>) {
    let clamped = ui_percent.min(100);
    let calibrated = if let Some(pts) = resolve_calibration_points(settings, monitor) {
        get_calibrated_value(clamped as f64, pts, false)
            .round()
            .clamp(0.0, 100.0) as u8
    } else {
        clamped
    };
    let (min, max) = resolve_remap(settings, monitor);
    if let Some(bp) = resolve_extended_minimum_breakpoint(settings, monitor) {
        let (hw_pct, gamma_pct) = split_extended_minimum(calibrated, bp);
        (remap_to_hardware(hw_pct, min, max), Some(gamma_pct))
    } else {
        (remap_to_hardware(calibrated, min, max), None)
    }
}

/// Inverse brightness codec: maps hardware brightness percentage (and optional active
/// gamma percentage) back to a UI slider percentage (`0..=100`) in exact reverse order
/// of [`ui_to_hardware_targets`]:
/// 1. inverse hardware range remap (`remap_from_hardware`),
/// 2. inverse extended-minimum merge (`merge_extended_minimum`, if enabled),
/// 3. inverse calibration curve (`get_calibrated_value(..., true)`).
pub fn hardware_to_ui_brightness(
    settings: &AppSettings,
    monitor: &MonitorInfo,
    hw_percent: u8,
    gamma_percent: Option<u8>,
) -> u8 {
    let (min, max) = resolve_remap(settings, monitor);
    let mut ui = if (min, max) != (0, 100) {
        remap_from_hardware(hw_percent, min, max)
    } else {
        hw_percent.min(100)
    };
    if let Some(bp) = resolve_extended_minimum_breakpoint(settings, monitor) {
        ui = merge_extended_minimum(ui, gamma_percent.unwrap_or(100), bp);
    }
    if let Some(pts) = resolve_calibration_points(settings, monitor) {
        ui = get_calibrated_value(ui as f64, pts, true)
            .round()
            .clamp(0.0, 100.0) as u8;
    }
    ui
}
