use crate::monitor::MonitorInfo;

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
