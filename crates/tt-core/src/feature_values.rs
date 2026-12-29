//! VCP feature value scaling matching Twinkle Tray's `src/feature-utils.js`.

/// Returns the effective maximum raw value for a feature (`100` when reported max is `0`).
pub fn get_feature_maximum(reported_max: u32) -> u32 {
    if reported_max > 0 {
        reported_max
    } else {
        100
    }
}

/// Computes the raw `[low, high]` range corresponding to percentage bounds `[min_pct, max_pct]`.
///
/// `min` rounds up and `max` rounds down so the slider never sends a value outside the range.
/// Invalid bounds fall back to `[0, 100]`.
pub fn get_feature_raw_range(reported_max: u32, min_pct: f64, max_pct: f64) -> (u32, u32) {
    let (min, max) = if min_pct.is_finite()
        && max_pct.is_finite()
        && min_pct >= 0.0
        && max_pct <= 100.0
        && min_pct <= max_pct
    {
        (min_pct, max_pct)
    } else {
        (0.0, 100.0)
    };
    let maximum = get_feature_maximum(reported_max) as f64;
    let low = ((min * maximum / 100.0).ceil()).min(maximum) as u32;
    let high = ((max * maximum / 100.0).floor()).max(low as f64) as u32;
    (low, high)
}

/// Converts a UI percentage (`0..=100`) to a raw DDC VCP value within `[min_pct, max_pct]`.
pub fn scale_feature(value_pct: f64, reported_max: u32, min_pct: f64, max_pct: f64) -> u32 {
    let (low, high) = get_feature_raw_range(reported_max, min_pct, max_pct);
    let percent = value_pct.clamp(0.0, 100.0);
    (low as f64 + percent * (high - low) as f64 / 100.0).round() as u32
}

/// Converts a raw DDC VCP value back to a UI percentage (`0.0..=100.0`).
pub fn unscale_feature(raw_value: f64, reported_max: u32, min_pct: f64, max_pct: f64) -> f64 {
    let (low, high) = get_feature_raw_range(reported_max, min_pct, max_pct);
    if high == low || !raw_value.is_finite() {
        return 0.0;
    }
    ((raw_value - low as f64) * 100.0 / (high - low) as f64).clamp(0.0, 100.0)
}
