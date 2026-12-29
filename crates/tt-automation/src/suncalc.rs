//! Pure Rust port of `mourner/suncalc` for solar position and twilight/sunrise/sunset times.
//!
//! Uses only `std` and Howard Hinnant's civil calendar conversions (no external date crates).

use std::f64::consts::PI;

const RAD: f64 = PI / 180.0;
const DAY_MS: f64 = 1000.0 * 60.0 * 60.0 * 24.0;
const J1970: f64 = 2_440_588.0;
const J2000: f64 = 2_451_545.0;
const J0: f64 = 0.0009;
/// Earth's obliquity of the ecliptic (radians).
const OBLIQUITY: f64 = RAD * 23.4397;

/// Standard solar event names matching `suncalc` JS keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SunTimeName {
    SolarNoon,
    Nadir,
    Sunrise,
    Sunset,
    SunriseEnd,
    SunsetStart,
    Dawn,
    Dusk,
    NauticalDawn,
    NauticalDusk,
    NightEnd,
    Night,
    GoldenHourEnd,
    GoldenHour,
}

impl SunTimeName {
    pub const ALL: [SunTimeName; 14] = [
        Self::SolarNoon,
        Self::Nadir,
        Self::Sunrise,
        Self::Sunset,
        Self::SunriseEnd,
        Self::SunsetStart,
        Self::Dawn,
        Self::Dusk,
        Self::NauticalDawn,
        Self::NauticalDusk,
        Self::NightEnd,
        Self::Night,
        Self::GoldenHourEnd,
        Self::GoldenHour,
    ];

    /// Parse a `suncalc` JS camelCase event name.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "solarNoon" => Some(Self::SolarNoon),
            "nadir" => Some(Self::Nadir),
            "sunrise" => Some(Self::Sunrise),
            "sunset" => Some(Self::Sunset),
            "sunriseEnd" => Some(Self::SunriseEnd),
            "sunsetStart" => Some(Self::SunsetStart),
            "dawn" => Some(Self::Dawn),
            "dusk" => Some(Self::Dusk),
            "nauticalDawn" => Some(Self::NauticalDawn),
            "nauticalDusk" => Some(Self::NauticalDusk),
            "nightEnd" => Some(Self::NightEnd),
            "night" => Some(Self::Night),
            "goldenHourEnd" => Some(Self::GoldenHourEnd),
            "goldenHour" => Some(Self::GoldenHour),
            _ => None,
        }
    }

    /// Return the `suncalc` JS camelCase event name.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SolarNoon => "solarNoon",
            Self::Nadir => "nadir",
            Self::Sunrise => "sunrise",
            Self::Sunset => "sunset",
            Self::SunriseEnd => "sunriseEnd",
            Self::SunsetStart => "sunsetStart",
            Self::Dawn => "dawn",
            Self::Dusk => "dusk",
            Self::NauticalDawn => "nauticalDawn",
            Self::NauticalDusk => "nauticalDusk",
            Self::NightEnd => "nightEnd",
            Self::Night => "night",
            Self::GoldenHourEnd => "goldenHourEnd",
            Self::GoldenHour => "goldenHour",
        }
    }
}

/// Solar position in radians matching `SunCalc.getPosition`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SunPosition {
    /// Azimuth in radians (0 = south, positive = west, matching `suncalc`).
    pub azimuth: f64,
    /// Altitude above horizon in radians.
    pub altitude: f64,
}

/// Calculated solar event timestamps in UTC Unix milliseconds.
///
/// Events that do not occur at the given latitude/date (e.g., polar day/night)
/// are represented as `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SunTimes {
    pub solar_noon: Option<i64>,
    pub nadir: Option<i64>,
    pub sunrise: Option<i64>,
    pub sunset: Option<i64>,
    pub sunrise_end: Option<i64>,
    pub sunset_start: Option<i64>,
    pub dawn: Option<i64>,
    pub dusk: Option<i64>,
    pub nautical_dawn: Option<i64>,
    pub nautical_dusk: Option<i64>,
    pub night_end: Option<i64>,
    pub night: Option<i64>,
    pub golden_hour_end: Option<i64>,
    pub golden_hour: Option<i64>,
}

impl SunTimes {
    pub fn get(&self, name: SunTimeName) -> Option<i64> {
        match name {
            SunTimeName::SolarNoon => self.solar_noon,
            SunTimeName::Nadir => self.nadir,
            SunTimeName::Sunrise => self.sunrise,
            SunTimeName::Sunset => self.sunset,
            SunTimeName::SunriseEnd => self.sunrise_end,
            SunTimeName::SunsetStart => self.sunset_start,
            SunTimeName::Dawn => self.dawn,
            SunTimeName::Dusk => self.dusk,
            SunTimeName::NauticalDawn => self.nautical_dawn,
            SunTimeName::NauticalDusk => self.nautical_dusk,
            SunTimeName::NightEnd => self.night_end,
            SunTimeName::Night => self.night,
            SunTimeName::GoldenHourEnd => self.golden_hour_end,
            SunTimeName::GoldenHour => self.golden_hour,
        }
    }

    pub fn get_by_str(&self, name: &str) -> Option<i64> {
        SunTimeName::parse(name).and_then(|n| self.get(n))
    }
}

#[inline]
fn to_julian(unix_ms: f64) -> f64 {
    unix_ms / DAY_MS - 0.5 + J1970
}

#[inline]
fn from_julian(j: f64) -> Option<i64> {
    if !j.is_finite() {
        return None;
    }
    let ms = (j + 0.5 - J1970) * DAY_MS;
    if ms.is_finite() {
        Some(ms.round() as i64)
    } else {
        None
    }
}

#[inline]
fn to_days(unix_ms: f64) -> f64 {
    to_julian(unix_ms) - J2000
}

#[inline]
fn right_ascension(l: f64, b: f64) -> f64 {
    (l.sin() * OBLIQUITY.cos() - b.tan() * OBLIQUITY.sin()).atan2(l.cos())
}

#[inline]
fn declination(l: f64, b: f64) -> f64 {
    (b.sin() * OBLIQUITY.cos() + b.cos() * OBLIQUITY.sin() * l.sin()).asin()
}

#[inline]
fn azimuth(h: f64, phi: f64, dec: f64) -> f64 {
    h.sin().atan2(h.cos() * phi.sin() - dec.tan() * phi.cos())
}

#[inline]
fn altitude(h: f64, phi: f64, dec: f64) -> f64 {
    (phi.sin() * dec.sin() + phi.cos() * dec.cos() * h.cos()).asin()
}

#[inline]
fn sidereal_time(d: f64, lw: f64) -> f64 {
    RAD * (280.16 + 360.985_623_5 * d) - lw
}

#[inline]
fn solar_mean_anomaly(d: f64) -> f64 {
    RAD * (357.5291 + 0.985_600_28 * d)
}

#[inline]
fn ecliptic_longitude(m: f64) -> f64 {
    let c = RAD * (1.9148 * m.sin() + 0.02 * (2.0 * m).sin() + 0.0003 * (3.0 * m).sin());
    let p = RAD * 102.9372; // perihelion of the Earth
    m + c + p + PI
}

#[inline]
fn sun_coords(d: f64) -> (f64, f64) {
    let m = solar_mean_anomaly(d);
    let l = ecliptic_longitude(m);
    (declination(l, 0.0), right_ascension(l, 0.0))
}

#[inline]
fn julian_cycle(d: f64, lw: f64) -> f64 {
    (d - J0 - lw / (2.0 * PI)).round()
}

/// Compute the Julian cycle key used by [`get_times`] for caching solar calculations.
#[inline]
pub(crate) fn julian_cycle_for_unix_ms(unix_ms: i64, lon_deg: f64) -> f64 {
    let lw = RAD * -lon_deg;
    let d = to_days(unix_ms as f64);
    julian_cycle(d, lw)
}

#[inline]
fn approx_transit(ht: f64, lw: f64, n: f64) -> f64 {
    J0 + (ht + lw) / (2.0 * PI) + n
}

#[inline]
fn observer_angle(height_m: f64) -> f64 {
    -2.076 * height_m.max(0.0).sqrt() / 60.0
}

/// Calculate the sun's position for a given UTC Unix timestamp (ms) and coordinates (degrees).
pub fn get_position(unix_ms: i64, lat_deg: f64, lon_deg: f64) -> SunPosition {
    let lw = RAD * -lon_deg;
    let phi = RAD * lat_deg;
    let d = to_days(unix_ms as f64);

    let (dec, ra) = sun_coords(d);
    let h = sidereal_time(d, lw) - ra;

    SunPosition {
        azimuth: azimuth(h, phi, dec),
        altitude: altitude(h, phi, dec),
    }
}

/// Calculate solar event times at sea level (`height_m = 0.0`).
pub fn get_times_at_surface(unix_ms: i64, lat_deg: f64, lon_deg: f64) -> SunTimes {
    get_times(unix_ms, lat_deg, lon_deg, 0.0)
}

/// Calculate solar event times matching `SunCalc.getTimes(date, lat, lng, height)`.
pub fn get_times(unix_ms: i64, lat_deg: f64, lon_deg: f64, height_m: f64) -> SunTimes {
    let lw = RAD * -lon_deg;
    let phi = RAD * lat_deg;
    let dh = observer_angle(height_m);

    let d = to_days(unix_ms as f64);
    let n = julian_cycle(d, lw);
    let ds = approx_transit(0.0, lw, n);

    let m = solar_mean_anomaly(ds);
    let l = ecliptic_longitude(m);
    let dec = declination(l, 0.0);

    let sin_phi_sin_dec = phi.sin() * dec.sin();
    let cos_phi_cos_dec = phi.cos() * dec.cos();
    let transit_corr = 0.0053 * m.sin() - 0.0069 * (2.0 * l).sin();

    let j_noon = J2000 + ds + transit_corr;

    let mut result = SunTimes {
        solar_noon: from_julian(j_noon),
        nadir: from_julian(j_noon - 0.5),
        ..SunTimes::default()
    };

    let pairs: [(f64, SunTimeName, SunTimeName); 6] = [
        (-0.833, SunTimeName::Sunrise, SunTimeName::Sunset),
        (-0.3, SunTimeName::SunriseEnd, SunTimeName::SunsetStart),
        (-6.0, SunTimeName::Dawn, SunTimeName::Dusk),
        (-12.0, SunTimeName::NauticalDawn, SunTimeName::NauticalDusk),
        (-18.0, SunTimeName::NightEnd, SunTimeName::Night),
        (6.0, SunTimeName::GoldenHourEnd, SunTimeName::GoldenHour),
    ];

    for (angle, rise_name, set_name) in pairs {
        let h0 = (angle + dh) * RAD;
        let w = ((h0.sin() - sin_phi_sin_dec) / cos_phi_cos_dec).acos();
        let a = approx_transit(w, lw, n);
        let j_set = J2000 + a + transit_corr;
        let j_rise = j_noon - (j_set - j_noon);

        let rise = from_julian(j_rise);
        let set = from_julian(j_set);

        match (rise_name, set_name) {
            (SunTimeName::Sunrise, SunTimeName::Sunset) => {
                result.sunrise = rise;
                result.sunset = set;
            }
            (SunTimeName::SunriseEnd, SunTimeName::SunsetStart) => {
                result.sunrise_end = rise;
                result.sunset_start = set;
            }
            (SunTimeName::Dawn, SunTimeName::Dusk) => {
                result.dawn = rise;
                result.dusk = set;
            }
            (SunTimeName::NauticalDawn, SunTimeName::NauticalDusk) => {
                result.nautical_dawn = rise;
                result.nautical_dusk = set;
            }
            (SunTimeName::NightEnd, SunTimeName::Night) => {
                result.night_end = rise;
                result.night = set;
            }
            (SunTimeName::GoldenHourEnd, SunTimeName::GoldenHour) => {
                result.golden_hour_end = rise;
                result.golden_hour = set;
            }
            _ => unreachable!(),
        }
    }

    result
}

/// Convert a UTC civil date/time to Unix milliseconds using Howard Hinnant's algorithm.
pub fn date_to_unix_ms(
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
) -> i64 {
    let y = if month <= 2 { year - 1 } else { year } as i64;
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let d = day as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    let secs = days * 86_400 + hour as i64 * 3_600 + minute as i64 * 60 + second as i64;
    secs * 1000
}

/// Convert Unix milliseconds to UTC `(year, month, day, hour, minute, second)`.
pub fn unix_ms_to_date(unix_ms: i64) -> (i32, u32, u32, u32, u32, u32) {
    let total_secs = unix_ms.div_euclid(1000);
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400) as u32;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (y + if m <= 2 { 1 } else { 0 }) as i32;

    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    (year, m as u32, d as u32, hour, minute, second)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_date_roundtrip() {
        let cases = [
            (1970, 1, 1, 0, 0, 0),
            (2013, 3, 5, 0, 0, 0),
            (2024, 2, 29, 23, 59, 59),
            (2026, 6, 1, 12, 30, 45),
        ];
        for (y, m, d, h, min, s) in cases {
            let ms = date_to_unix_ms(y, m, d, h, min, s);
            assert_eq!(unix_ms_to_date(ms), (y, m, d, h, min, s));
        }
    }

    #[test]
    fn suncalc_known_london_times() {
        // Known reference values from mourner/suncalc README/test suite:
        // date = 2013-03-05T00:00:00Z, lat = 50.5, lon = 30.5
        let date_ms = date_to_unix_ms(2013, 3, 5, 0, 0, 0);
        let times = get_times_at_surface(date_ms, 50.5, 30.5);

        // suncalc test asserts:
        // solarNoon: 2013-03-05T10:10:57Z
        // sunrise:   2013-03-05T04:34:56Z
        // sunset:    2013-03-05T15:46:57Z
        let check = |actual: Option<i64>, expected: (i32, u32, u32, u32, u32, u32)| {
            let actual_ms = actual.expect("expected solar event");
            let expected_ms = date_to_unix_ms(
                expected.0, expected.1, expected.2, expected.3, expected.4, expected.5,
            );
            let diff_secs = (actual_ms - expected_ms).abs() / 1000;
            assert!(
                diff_secs <= 5,
                "diff {diff_secs}s too large: got {:?}, expected {:?}",
                unix_ms_to_date(actual_ms),
                expected
            );
        };

        check(times.solar_noon, (2013, 3, 5, 10, 10, 57));
        check(times.sunrise, (2013, 3, 5, 4, 34, 56));
        check(times.sunset, (2013, 3, 5, 15, 46, 57));
        check(times.dawn, (2013, 3, 5, 4, 2, 17));
        check(times.dusk, (2013, 3, 5, 16, 19, 36));
    }

    #[test]
    fn polar_night_returns_none() {
        // Tromso, Norway in December: sun does not rise.
        let date_ms = date_to_unix_ms(2026, 12, 21, 12, 0, 0);
        let times = get_times_at_surface(date_ms, 69.65, 18.96);
        assert!(times.sunrise.is_none());
        assert!(times.sunset.is_none());
        assert!(times.solar_noon.is_some());
    }

    #[test]
    fn sun_position_matches_reference() {
        let date_ms = date_to_unix_ms(2013, 3, 5, 10, 0, 0);
        let pos = get_position(date_ms, 50.5, 30.5);
        assert!(pos.altitude > 0.4 && pos.altitude < 0.7);
        assert!(pos.azimuth.is_finite());
    }
}
