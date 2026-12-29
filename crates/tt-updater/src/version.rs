//! CalVer version parsing and comparison (`<yyyy>.<MMdd>.<HHmmss>`).

/// Parses a CalVer (or 3-part numeric) version string such as `2026.1229.181200`,
/// `v2026.1229.181200`, or `0.1.0-dev` into `(major, minor, patch)`.
///
/// Tolerates an optional leading `v`/`V` and optional `-prerelease`/`+build` suffix.
/// Requires exactly 3 ASCII-digit dot-separated segments.
pub fn parse_calver(v: &str) -> Option<(u32, u32, u32)> {
    let trimmed = v.trim();
    let without_prefix = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let core = without_prefix.split(['-', '+']).next()?;
    if core.is_empty() {
        return None;
    }

    let mut parts = core.split('.');
    let p0 = parts.next()?;
    let p1 = parts.next()?;
    let p2 = parts.next()?;
    if parts.next().is_some() {
        return None;
    }

    if !is_ascii_digits(p0) || !is_ascii_digits(p1) || !is_ascii_digits(p2) {
        return None;
    }

    let year: u32 = p0.parse().ok()?;
    let mmdd: u32 = p1.parse().ok()?;
    let hhmmss: u32 = p2.parse().ok()?;
    Some((year, mmdd, hhmmss))
}

fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// Returns `true` when `candidate` is strictly newer than `current`.
///
/// Returns `false` if either version fails to parse.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_calver(candidate), parse_calver(current)) {
        (Some(c), Some(cur)) => c > cur,
        _ => false,
    }
}
