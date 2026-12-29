//! DDC/CI audio volume (`0x62`) scaling matching Twinkle Tray's `src/volume-utils.js`.

/// Resolves the effective volume maximum.
///
/// Honors explicit overrides in `1..=0xFFFF`. If a display reports `0xFFFF` while its
/// current raw reading is `<= 100`, treats the effective maximum as `100`.
pub fn get_volume_maximum(current_raw: u32, reported_max: u32, override_max: Option<u32>) -> u32 {
    if let Some(ov) = override_max {
        if (1..=0xFFFF).contains(&ov) {
            return ov;
        }
    }
    if reported_max == 0xFFFF && current_raw <= 100 {
        return 100;
    }
    if reported_max > 0 {
        reported_max
    } else {
        100
    }
}

fn volume_range(min_pct: f64, max_pct: f64) -> (f64, f64) {
    if min_pct.is_finite()
        && max_pct.is_finite()
        && min_pct >= 0.0
        && max_pct <= 100.0
        && min_pct <= max_pct
    {
        (min_pct, max_pct)
    } else {
        (0.0, 100.0)
    }
}

/// Converts a UI volume percentage (`0..=100`) to a raw DDC value.
pub fn scale_volume(
    value_pct: f64,
    current_raw: u32,
    reported_max: u32,
    override_max: Option<u32>,
    min_pct: f64,
    max_pct: f64,
) -> u32 {
    let (min, max) = volume_range(min_pct, max_pct);
    let percent = value_pct.clamp(0.0, 100.0);
    let vol_max = get_volume_maximum(current_raw, reported_max, override_max) as f64;
    ((min + percent * (max - min) / 100.0) * vol_max / 100.0).round() as u32
}

/// Converts a raw DDC volume value to a UI percentage (`0.0..=100.0`).
pub fn unscale_volume(
    raw_value: f64,
    reported_max: u32,
    override_max: Option<u32>,
    min_pct: f64,
    max_pct: f64,
) -> f64 {
    let (min, max) = volume_range(min_pct, max_pct);
    if (min - max).abs() < f64::EPSILON || !raw_value.is_finite() {
        return 0.0;
    }
    let vol_max = get_volume_maximum(raw_value.max(0.0) as u32, reported_max, override_max) as f64;
    let percent = raw_value * 100.0 / vol_max;
    ((percent - min) * 100.0 / (max - min)).clamp(0.0, 100.0)
}
