//! Time-of-day brightness scheduler matching Twinkle Tray's `adjustmentTimes` logic.
//!
//! Parity targets:
//! - `src/electron.js` (`getAdjustmentMinutes`, `sortAdjustmentTimes`,
//!   `getCurrentAdjustmentEvent`, `getNextAdjustmentEvent`,
//!   `getCurrentAdjustmentEventLERP`, `applyCurrentAdjustmentEvent`)
//! - `tests/adjustment-times.test.cjs`

use crate::suncalc::{get_times_at_surface, julian_cycle_for_unix_ms, unix_ms_to_date, SunTimes};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Transition speed for time-of-day brightness adjustments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AdjustmentSpeed {
    Instant,
    Slow,
    #[default]
    Medium,
    Fast,
    VeryFast,
}

impl AdjustmentSpeed {
    /// Approximate step interval in milliseconds matching Twinkle Tray's transition cadence.
    pub fn step_interval_ms(&self) -> u64 {
        match self {
            Self::Instant => 0,
            Self::Slow => 500,
            Self::Medium => 100,
            Self::Fast => 40,
            Self::VeryFast => 15,
        }
    }

    /// Maximum percent change per step.
    pub fn step_delta(&self) -> u8 {
        match self {
            Self::Instant => 100,
            Self::Slow => 1,
            Self::Medium => 1,
            Self::Fast => 2,
            Self::VeryFast => 5,
        }
    }
}

/// A single scheduled brightness event.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdjustmentEvent {
    #[serde(default)]
    pub time: String,
    #[serde(default)]
    pub use_sun_calc: bool,
    #[serde(default)]
    pub sun_calc: Option<String>,
    /// Offset in minutes added to the resolved solar time (may be negative).
    #[serde(default)]
    pub offset: i32,
    /// Target brightness (0..=100) for linked mode.
    #[serde(default)]
    pub brightness: u8,
    /// Per-monitor brightness targets (`< 0` means skip/unchanged).
    #[serde(default)]
    pub monitors: BTreeMap<String, i16>,
}

/// Configuration for [`TimeScheduler`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedulerConfig {
    #[serde(default)]
    pub adjustment_times: Vec<AdjustmentEvent>,
    #[serde(default)]
    pub adjustment_time_individual_displays: bool,
    #[serde(default)]
    pub adjustment_time_speed: AdjustmentSpeed,
    #[serde(default)]
    pub adjustment_time_animate: bool,
    #[serde(default)]
    pub adjustment_time_latitude: f64,
    #[serde(default)]
    pub adjustment_time_longitude: f64,
    #[serde(default)]
    pub check_time_at_startup: bool,
    #[serde(default = "default_true")]
    pub check_time_at_startup_after_sleep: bool,
}

fn default_true() -> bool {
    true
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            adjustment_times: Vec::new(),
            adjustment_time_individual_displays: false,
            adjustment_time_speed: AdjustmentSpeed::Instant,
            adjustment_time_animate: false,
            adjustment_time_latitude: 0.0,
            adjustment_time_longitude: 0.0,
            check_time_at_startup: false,
            check_time_at_startup_after_sleep: true,
        }
    }
}

/// Snapshot of local wall-clock time and UTC timestamp for deterministic scheduling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTimeSnapshot {
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub unix_ms: i64,
    /// Offset in minutes to add to UTC to obtain local time (e.g., `-240` for EDT, `-300` for EST).
    pub utc_offset_minutes: i32,
}

impl LocalTimeSnapshot {
    pub fn minutes_of_day(&self) -> i32 {
        (self.hour as i32) * 60 + (self.minute as i32)
    }

    pub fn utc_ms_to_local_minutes(&self, utc_ms: i64) -> i32 {
        let local_ms = utc_ms + (self.utc_offset_minutes as i64) * 60_000;
        let (_, _, _, h, m, _) = unix_ms_to_date(local_ms);
        (h as i32) * 60 + (m as i32)
    }
}

/// An adjustment event paired with its resolved minute-of-day (`0..=1439`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedEvent {
    pub event: AdjustmentEvent,
    pub minutes: i32,
}

/// Result of interpolating between the current and next adjustment event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LerpResult {
    Linked(u8),
    Individual(BTreeMap<String, u8>),
}

/// Single step in a smooth brightness transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransitionStep {
    pub next_brightness: u8,
    pub done: bool,
    pub interval_ms: u64,
}

/// Options controlling a single [`TimeScheduler::evaluate_tick_with`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TickOptions {
    pub force: bool,
    pub instant: bool,
    pub paused: bool,
    pub user_idle_dimmed: bool,
}

/// Action returned by [`TimeScheduler::evaluate_tick`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledAction {
    pub event: ResolvedEvent,
    pub lerp: Option<LerpResult>,
    pub instant: bool,
    pub speed: AdjustmentSpeed,
}

/// Arbitration policy when both ambient light sensor and time-of-day schedules are enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArbitrationMode {
    /// Use the light sensor when a reading is available; fall back to time schedules otherwise.
    LightSensorWithScheduleFallback,
    /// Time schedules take precedence over the light sensor whenever rules are active.
    ScheduleOverridesLightSensor,
    /// Light sensor controls brightness up to the currently active scheduled brightness cap.
    ScheduleCapsLightSensor,
}

/// Arbitrate between an optional ambient light sensor target and an optional scheduled target.
pub fn arbitrate_automation_target(
    mode: ArbitrationMode,
    sensor_target: Option<u8>,
    schedule_target: Option<u8>,
) -> Option<u8> {
    match mode {
        ArbitrationMode::LightSensorWithScheduleFallback => sensor_target.or(schedule_target),
        ArbitrationMode::ScheduleOverridesLightSensor => schedule_target.or(sensor_target),
        ArbitrationMode::ScheduleCapsLightSensor => match (sensor_target, schedule_target) {
            (Some(s), Some(t)) => Some(s.min(t)),
            (Some(s), None) => Some(s),
            (None, Some(t)) => Some(t),
            (None, None) => None,
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LastEventRecord {
    day: u32,
    minutes: i32,
    wrapped: bool,
}

#[derive(Debug, Clone, Copy)]
struct CachedSunTimes {
    julian_cycle_bits: u64,
    lat_bits: u64,
    lon_bits: u64,
    times: SunTimes,
}

struct BorrowedEventScan<'a> {
    current: Option<(&'a AdjustmentEvent, i32)>,
    next: Option<(&'a AdjustmentEvent, i32)>,
    wrapped: bool,
}

/// Parse `"HH:MM"` into minutes since midnight (`0..=1439`), matching `Utils.parseTime`.
pub fn parse_time(time: &str) -> Option<i32> {
    let mut parts = time.split(':');
    let h: i32 = parts.next()?.trim().parse().ok()?;
    let m: i32 = parts.next()?.trim().parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(h * 60 + m)
}

/// Linear interpolation matching `Utils.lerp`.
#[inline]
fn lerp_f64(start: f64, finish: f64, perc: f64) -> f64 {
    start * (1.0 - perc) + finish * perc
}

/// Compute one smooth transition step from `current` toward `target`.
pub fn compute_transition_step(current: u8, target: u8, speed: AdjustmentSpeed) -> TransitionStep {
    let cur = current.min(100);
    let tgt = target.min(100);
    if cur == tgt || speed == AdjustmentSpeed::Instant {
        return TransitionStep {
            next_brightness: tgt,
            done: true,
            interval_ms: 0,
        };
    }

    let delta = speed.step_delta() as i16;
    let diff = (tgt as i16) - (cur as i16);
    let next = if diff.abs() <= delta {
        tgt
    } else if diff > 0 {
        (cur as i16 + delta) as u8
    } else {
        (cur as i16 - delta) as u8
    };

    TransitionStep {
        next_brightness: next,
        done: next == tgt,
        interval_ms: speed.step_interval_ms(),
    }
}

/// Pure, deterministic time-of-day brightness scheduler.
pub struct TimeScheduler {
    pub config: SchedulerConfig,
    last_time_event: Option<LastEventRecord>,
    sun_times_cache: Option<CachedSunTimes>,
}

impl TimeScheduler {
    pub fn new(config: SchedulerConfig) -> Self {
        Self {
            config,
            last_time_event: None,
            sun_times_cache: None,
        }
    }

    /// Resolve or fetch cached `SunTimes` for the current `config` coordinates and `unix_ms`.
    /// Skips solar computation entirely when no rule has `use_sun_calc == true`.
    fn resolve_sun_times(&mut self, unix_ms: i64) -> SunTimes {
        if !self.config.adjustment_times.iter().any(|e| e.use_sun_calc) {
            return SunTimes::default();
        }
        let lat = self.config.adjustment_time_latitude;
        let lon = self.config.adjustment_time_longitude;
        let cycle = julian_cycle_for_unix_ms(unix_ms, lon);
        if cycle.is_finite() && lat.is_finite() && lon.is_finite() {
            let cycle_bits = cycle.to_bits();
            let lat_bits = lat.to_bits();
            let lon_bits = lon.to_bits();
            if let Some(cached) = self.sun_times_cache {
                if cached.julian_cycle_bits == cycle_bits
                    && cached.lat_bits == lat_bits
                    && cached.lon_bits == lon_bits
                {
                    return cached.times;
                }
            }
            let times = get_times_at_surface(unix_ms, lat, lon);
            self.sun_times_cache = Some(CachedSunTimes {
                julian_cycle_bits: cycle_bits,
                lat_bits,
                lon_bits,
                times,
            });
            times
        } else {
            get_times_at_surface(unix_ms, lat, lon)
        }
    }

    /// Resolve a solar event name + offset using the provided `SunTimes` and a timezone mapping
    /// closure `offset_for_utc_ms(utc_ms) -> utc_offset_minutes`.
    ///
    /// Using a closure allows exact parity with DST spring-forward/fall-back transitions where the
    /// solar event timestamp and the offset-shifted timestamp fall on different UTC offsets.
    pub fn resolve_solar_minutes_with_times<F>(
        sun_times: &SunTimes,
        time_name: &str,
        offset_minutes: i32,
        offset_for_utc_ms: F,
    ) -> Option<i32>
    where
        F: Fn(i64) -> i32,
    {
        let base_utc_ms = sun_times.get_by_str(time_name)?;
        let shifted_utc_ms = base_utc_ms + (offset_minutes as i64) * 60_000;
        let tz_offset_min = offset_for_utc_ms(shifted_utc_ms);
        let local_ms = shifted_utc_ms + (tz_offset_min as i64) * 60_000;
        let (_, _, _, h, m, _) = unix_ms_to_date(local_ms);
        Some((h as i32) * 60 + (m as i32))
    }

    /// Resolve an event's minute-of-day using `sun_times` and a timezone offset closure.
    pub fn get_adjustment_minutes_with_times<F>(
        event: &AdjustmentEvent,
        sun_times: &SunTimes,
        offset_for_utc_ms: F,
    ) -> Option<i32>
    where
        F: Fn(i64) -> i32,
    {
        if event.use_sun_calc {
            let name = event.sun_calc.as_deref().unwrap_or("solarNoon");
            Self::resolve_solar_minutes_with_times(sun_times, name, event.offset, offset_for_utc_ms)
        } else {
            parse_time(&event.time)
        }
    }

    /// Resolve an event's minute-of-day from a [`LocalTimeSnapshot`].
    pub fn get_adjustment_minutes(
        &self,
        event: &AdjustmentEvent,
        snapshot: &LocalTimeSnapshot,
    ) -> Option<i32> {
        let sun_times = if event.use_sun_calc {
            get_times_at_surface(
                snapshot.unix_ms,
                self.config.adjustment_time_latitude,
                self.config.adjustment_time_longitude,
            )
        } else {
            SunTimes::default()
        };
        Self::get_adjustment_minutes_with_times(event, &sun_times, |_| snapshot.utc_offset_minutes)
    }

    /// Sort `config.adjustment_times` in place by resolved time without mutating `event.time`.
    /// Unavailable solar events are placed at the end (matching `#1299`).
    pub fn sort_adjustment_times_with<F>(&mut self, sun_times: &SunTimes, offset_for_utc_ms: F)
    where
        F: Fn(i64) -> i32,
    {
        if self.config.adjustment_times.is_empty() {
            return;
        }
        let mut keyed: Vec<(i32, usize, AdjustmentEvent)> = self
            .config
            .adjustment_times
            .drain(..)
            .enumerate()
            .map(|(idx, ev)| {
                let mins =
                    Self::get_adjustment_minutes_with_times(&ev, sun_times, &offset_for_utc_ms)
                        .unwrap_or(i32::MAX);
                (mins, idx, ev)
            })
            .collect();
        keyed.sort_by_key(|(mins, idx, _)| (*mins, *idx));
        self.config.adjustment_times = keyed.into_iter().map(|(_, _, ev)| ev).collect();
    }

    /// Sort `config.adjustment_times` using the snapshot's date and coordinates.
    pub fn sort_adjustment_times(&mut self, snapshot: &LocalTimeSnapshot) {
        let sun_times = self.resolve_sun_times(snapshot.unix_ms);
        self.sort_adjustment_times_with(&sun_times, |_| snapshot.utc_offset_minutes);
    }

    /// Scan `events` once without cloning, resolving `current` (with overnight wraparound to
    /// the latest rule of the day between `00:00` and the first morning rule) and `next`
    /// (wrapping to the earliest rule of the day).
    fn scan_events_with<'a, F>(
        events: &'a [AdjustmentEvent],
        snapshot: &LocalTimeSnapshot,
        sun_times: &SunTimes,
        offset_for_utc_ms: &F,
    ) -> BorrowedEventScan<'a>
    where
        F: Fn(i64) -> i32,
    {
        let now_value = snapshot.minutes_of_day();
        let mut cur_le: Option<(&'a AdjustmentEvent, i32)> = None;
        let mut next_gt: Option<(&'a AdjustmentEvent, i32)> = None;
        let mut earliest: Option<(&'a AdjustmentEvent, i32)> = None;
        let mut latest: Option<(&'a AdjustmentEvent, i32)> = None;

        for event in events {
            let Some(event_value) =
                Self::get_adjustment_minutes_with_times(event, sun_times, offset_for_utc_ms)
            else {
                continue;
            };

            if event_value <= now_value && cur_le.is_none_or(|(_, m)| m <= event_value) {
                cur_le = Some((event, event_value));
            }
            if event_value > now_value && next_gt.is_none_or(|(_, m)| event_value < m) {
                next_gt = Some((event, event_value));
            }
            if earliest.is_none_or(|(_, m)| event_value < m) {
                earliest = Some((event, event_value));
            }
            if latest.is_none_or(|(_, m)| m <= event_value) {
                latest = Some((event, event_value));
            }
        }

        if let Some(current) = cur_le {
            BorrowedEventScan {
                current: Some(current),
                next: next_gt.or(earliest),
                wrapped: false,
            }
        } else if let Some(last) = latest {
            BorrowedEventScan {
                current: Some(last),
                next: next_gt.or(earliest),
                wrapped: true,
            }
        } else {
            BorrowedEventScan {
                current: None,
                next: None,
                wrapped: false,
            }
        }
    }

    fn compute_lerp_borrowed(
        individual_displays: bool,
        now_value: i32,
        current: (&AdjustmentEvent, i32),
        next: (&AdjustmentEvent, i32),
    ) -> Option<LerpResult> {
        if current.1 == next.1 {
            return None;
        }

        let mut next_minutes = next.1;
        let mut adj_now = now_value;
        if current.1 > next_minutes {
            next_minutes += 1440;
            if adj_now < current.1 {
                adj_now += 1440;
            }
        }

        let span = (next_minutes - current.1) as f64;
        let now_rel = (adj_now - current.1) as f64;
        let percent = (1.0 - ((span - now_rel) / span)).clamp(0.0, 1.0);

        if individual_displays {
            let mut out = BTreeMap::new();
            for (key, next_val) in &next.0.monitors {
                if let Some(&cur_val) = current.0.monitors.get(key) {
                    if cur_val >= 0 && *next_val >= 0 {
                        let v = lerp_f64(cur_val as f64, *next_val as f64, percent)
                            .round()
                            .clamp(0.0, 100.0) as u8;
                        out.insert(key.clone(), v);
                    }
                }
            }
            Some(LerpResult::Individual(out))
        } else {
            let v = lerp_f64(
                current.0.brightness as f64,
                next.0.brightness as f64,
                percent,
            )
            .round()
            .clamp(0.0, 100.0) as u8;
            Some(LerpResult::Linked(v))
        }
    }

    /// Get the currently active adjustment event at `snapshot` using caller-provided `SunTimes`.
    /// Between `00:00` and the earliest scheduled event, wraps around to the latest valid rule.
    pub fn get_current_event_with<F>(
        &self,
        snapshot: &LocalTimeSnapshot,
        sun_times: &SunTimes,
        offset_for_utc_ms: F,
    ) -> Option<ResolvedEvent>
    where
        F: Fn(i64) -> i32,
    {
        let scan = Self::scan_events_with(
            &self.config.adjustment_times,
            snapshot,
            sun_times,
            &offset_for_utc_ms,
        );
        scan.current.map(|(event, minutes)| ResolvedEvent {
            event: event.clone(),
            minutes,
        })
    }

    /// Get the next scheduled adjustment event after the current event (wrapping to earliest).
    pub fn get_next_event_with<F>(
        &self,
        snapshot: &LocalTimeSnapshot,
        sun_times: &SunTimes,
        offset_for_utc_ms: F,
    ) -> Option<ResolvedEvent>
    where
        F: Fn(i64) -> i32,
    {
        let scan = Self::scan_events_with(
            &self.config.adjustment_times,
            snapshot,
            sun_times,
            &offset_for_utc_ms,
        );
        scan.current?;
        scan.next.map(|(event, minutes)| ResolvedEvent {
            event: event.clone(),
            minutes,
        })
    }

    /// Compute the interpolated brightness between the current and next valid event.
    /// Returns `None` if there is fewer than 2 valid distinct-time events.
    pub fn get_current_lerp_with<F>(
        &self,
        snapshot: &LocalTimeSnapshot,
        sun_times: &SunTimes,
        offset_for_utc_ms: F,
    ) -> Option<LerpResult>
    where
        F: Fn(i64) -> i32,
    {
        let scan = Self::scan_events_with(
            &self.config.adjustment_times,
            snapshot,
            sun_times,
            &offset_for_utc_ms,
        );
        let current = scan.current?;
        let next = scan.next?;
        Self::compute_lerp_borrowed(
            self.config.adjustment_time_individual_displays,
            snapshot.minutes_of_day(),
            current,
            next,
        )
    }

    /// Evaluate a scheduler tick using explicit `SunTimes` and timezone offset closure.
    pub fn evaluate_tick_with<F>(
        &mut self,
        snapshot: &LocalTimeSnapshot,
        sun_times: &SunTimes,
        offset_for_utc_ms: F,
        options: TickOptions,
    ) -> Option<ScheduledAction>
    where
        F: Fn(i64) -> i32,
    {
        if options.paused || options.user_idle_dimmed || self.config.adjustment_times.is_empty() {
            return None;
        }

        let scan = Self::scan_events_with(
            &self.config.adjustment_times,
            snapshot,
            sun_times,
            &offset_for_utc_ms,
        );
        let (found_event, found_minutes) = scan.current?;
        let found_wrapped = scan.wrapped;

        if options.force {
            self.last_time_event = None;
        } else if let Some(last) = self.last_time_event {
            if last.day != snapshot.day {
                if found_wrapped && last.minutes == found_minutes {
                    // Same overnight evening rule continuing past midnight; keep deduplicated.
                    self.last_time_event = Some(LastEventRecord {
                        day: snapshot.day,
                        minutes: found_minutes,
                        wrapped: true,
                    });
                } else {
                    self.last_time_event = None;
                }
            }
        }

        let is_new = match self.last_time_event {
            None => true,
            Some(last) => {
                if last.wrapped && !found_wrapped {
                    true
                } else if !last.wrapped && found_wrapped {
                    false
                } else {
                    last.minutes < found_minutes
                }
            }
        };

        if is_new || self.config.adjustment_time_animate {
            let lerp = if self.config.adjustment_time_animate {
                scan.next.and_then(|next| {
                    Self::compute_lerp_borrowed(
                        self.config.adjustment_time_individual_displays,
                        snapshot.minutes_of_day(),
                        (found_event, found_minutes),
                        next,
                    )
                })
            } else {
                None
            };

            let mut resolved = ResolvedEvent {
                event: found_event.clone(),
                minutes: found_minutes,
            };
            if let Some(LerpResult::Linked(level)) = lerp {
                resolved.event.brightness = level;
            }

            self.last_time_event = Some(LastEventRecord {
                day: snapshot.day,
                minutes: found_minutes,
                wrapped: found_wrapped,
            });

            Some(ScheduledAction {
                event: resolved,
                lerp,
                instant: options.instant
                    || self.config.adjustment_time_speed == AdjustmentSpeed::Instant,
                speed: self.config.adjustment_time_speed,
            })
        } else {
            None
        }
    }

    /// Evaluate a scheduler tick using cached `SunTimes` and a DST-aware timezone offset closure.
    pub fn evaluate_tick_with_tz<F>(
        &mut self,
        snapshot: &LocalTimeSnapshot,
        offset_for_utc_ms: F,
        options: TickOptions,
    ) -> Option<ScheduledAction>
    where
        F: Fn(i64) -> i32,
    {
        if options.paused || options.user_idle_dimmed || self.config.adjustment_times.is_empty() {
            return None;
        }
        let sun_times = self.resolve_sun_times(snapshot.unix_ms);
        self.evaluate_tick_with(snapshot, &sun_times, offset_for_utc_ms, options)
    }

    /// Resolve the currently active scheduled event and optional LERP target without mutating
    /// deduplication state (useful for light-sensor cap arbitration).
    pub fn active_action_with_tz<F>(
        &mut self,
        snapshot: &LocalTimeSnapshot,
        offset_for_utc_ms: F,
    ) -> Option<ScheduledAction>
    where
        F: Fn(i64) -> i32,
    {
        if self.config.adjustment_times.is_empty() {
            return None;
        }
        let sun_times = self.resolve_sun_times(snapshot.unix_ms);
        let scan = Self::scan_events_with(
            &self.config.adjustment_times,
            snapshot,
            &sun_times,
            &offset_for_utc_ms,
        );
        let (found_event, found_minutes) = scan.current?;
        let lerp = if self.config.adjustment_time_animate {
            scan.next.and_then(|next| {
                Self::compute_lerp_borrowed(
                    self.config.adjustment_time_individual_displays,
                    snapshot.minutes_of_day(),
                    (found_event, found_minutes),
                    next,
                )
            })
        } else {
            None
        };
        let mut resolved = ResolvedEvent {
            event: found_event.clone(),
            minutes: found_minutes,
        };
        if let Some(LerpResult::Linked(level)) = lerp {
            resolved.event.brightness = level;
        }
        Some(ScheduledAction {
            event: resolved,
            lerp,
            instant: self.config.adjustment_time_speed == AdjustmentSpeed::Instant,
            speed: self.config.adjustment_time_speed,
        })
    }

    /// Evaluate a scheduler tick using the configured lat/lon and snapshot's UTC offset.
    pub fn evaluate_tick(
        &mut self,
        snapshot: &LocalTimeSnapshot,
        force: bool,
        instant: bool,
        paused: bool,
        user_idle_dimmed: bool,
    ) -> Option<ScheduledAction> {
        self.evaluate_tick_with_tz(
            snapshot,
            |_| snapshot.utc_offset_minutes,
            TickOptions {
                force,
                instant,
                paused,
                user_idle_dimmed,
            },
        )
    }

    /// Handle startup check according to `check_time_at_startup` using a DST-aware timezone closure.
    pub fn on_startup_with_tz<F>(
        &mut self,
        snapshot: &LocalTimeSnapshot,
        offset_for_utc_ms: F,
    ) -> Option<ScheduledAction>
    where
        F: Fn(i64) -> i32,
    {
        if !self.config.check_time_at_startup {
            return None;
        }
        self.evaluate_tick_with_tz(
            snapshot,
            offset_for_utc_ms,
            TickOptions {
                force: true,
                instant: true,
                paused: false,
                user_idle_dimmed: false,
            },
        )
    }

    /// Handle startup check according to `check_time_at_startup`.
    pub fn on_startup(&mut self, snapshot: &LocalTimeSnapshot) -> Option<ScheduledAction> {
        self.on_startup_with_tz(snapshot, |_| snapshot.utc_offset_minutes)
    }

    /// Handle wake-from-sleep according to `check_time_at_startup_after_sleep` with a DST-aware
    /// timezone closure and optional `catchup_window_minutes` (`0` = unlimited).
    pub fn on_resume_after_sleep_with_tz<F>(
        &mut self,
        snapshot: &LocalTimeSnapshot,
        offset_for_utc_ms: F,
        catchup_window_minutes: u32,
    ) -> Option<ScheduledAction>
    where
        F: Fn(i64) -> i32,
    {
        if !self.config.check_time_at_startup_after_sleep || self.config.adjustment_times.is_empty()
        {
            return None;
        }
        let sun_times = self.resolve_sun_times(snapshot.unix_ms);
        if catchup_window_minutes > 0 {
            let scan = Self::scan_events_with(
                &self.config.adjustment_times,
                snapshot,
                &sun_times,
                &offset_for_utc_ms,
            );
            let (_, found_minutes) = scan.current?;
            let now_minutes = snapshot.minutes_of_day();
            let elapsed = if scan.wrapped {
                (now_minutes + 1440) - found_minutes
            } else {
                now_minutes - found_minutes
            };
            if elapsed > catchup_window_minutes as i32 {
                return None;
            }
        }
        self.evaluate_tick_with(
            snapshot,
            &sun_times,
            offset_for_utc_ms,
            TickOptions {
                force: true,
                instant: true,
                paused: false,
                user_idle_dimmed: false,
            },
        )
    }

    /// Handle wake-from-sleep according to `check_time_at_startup_after_sleep`.
    pub fn on_resume_after_sleep(
        &mut self,
        snapshot: &LocalTimeSnapshot,
    ) -> Option<ScheduledAction> {
        self.on_resume_after_sleep_with_tz(snapshot, |_| snapshot.utc_offset_minutes, 0)
    }

    /// Mark an event as already seen for the given day (useful when startup check was skipped
    /// at the exact boundary or externally overridden).
    pub fn clear_last_event(&mut self) {
        self.last_time_event = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::suncalc::date_to_unix_ms;

    fn test_sun_times() -> SunTimes {
        // Matches tests/adjustment-times.test.cjs local mock times (UTC = local for offset 0)
        SunTimes {
            golden_hour: Some(date_to_unix_ms(2026, 6, 1, 19, 44, 0)),
            sunrise: Some(date_to_unix_ms(2026, 6, 1, 5, 20, 0)),
            night: None,
            ..SunTimes::default()
        }
    }

    fn snap(day: u32, hour: u32, minute: u32) -> LocalTimeSnapshot {
        LocalTimeSnapshot {
            day,
            hour,
            minute,
            unix_ms: date_to_unix_ms(2026, 6, day, hour, minute, 0),
            utc_offset_minutes: 0,
        }
    }

    #[test]
    fn skipping_startup_check_still_allows_later_adjustments_that_day() {
        let mut sched = TimeScheduler::new(SchedulerConfig {
            adjustment_times: vec![
                AdjustmentEvent {
                    time: "10:00".into(),
                    brightness: 30,
                    ..Default::default()
                },
                AdjustmentEvent {
                    time: "12:01".into(),
                    brightness: 80,
                    ..Default::default()
                },
            ],
            check_time_at_startup: false,
            ..Default::default()
        });
        let st = test_sun_times();
        let mut writes = Vec::new();

        // Startup at 12:00 with check_time_at_startup = false does nothing
        assert!(sched.on_startup(&snap(1, 12, 0)).is_none());
        assert!(writes.is_empty());

        // At 12:01, the new scheduled event fires once
        let instant_opts = TickOptions {
            instant: true,
            ..Default::default()
        };
        if let Some(a) = sched.evaluate_tick_with(&snap(1, 12, 1), &st, |_| 0, instant_opts) {
            writes.push(a.event.event.brightness);
        }
        // Repeated tick at 12:01 does not re-fire
        assert!(sched
            .evaluate_tick_with(&snap(1, 12, 1), &st, |_| 0, instant_opts)
            .is_none());
        assert_eq!(writes, vec![80]);

        // Forced tick re-applies
        if let Some(a) = sched.evaluate_tick_with(
            &snap(1, 12, 1),
            &st,
            |_| 0,
            TickOptions {
                force: true,
                instant: true,
                ..Default::default()
            },
        ) {
            writes.push(a.event.event.brightness);
        }
        assert_eq!(writes, vec![80, 80]);
    }

    #[test]
    fn solar_adjustments_use_resolved_time_and_offset_for_ordering_and_execution() {
        let golden = AdjustmentEvent {
            time: "10:59".into(),
            use_sun_calc: true,
            sun_calc: Some("goldenHour".into()),
            brightness: 50,
            ..Default::default()
        };
        let fixed = AdjustmentEvent {
            time: "12:59".into(),
            brightness: 60,
            ..Default::default()
        };
        let early = AdjustmentEvent {
            time: "21:00".into(),
            use_sun_calc: true,
            sun_calc: Some("sunrise".into()),
            offset: -315,
            brightness: 70,
            ..Default::default()
        };
        let later = AdjustmentEvent {
            offset: 30,
            brightness: 40,
            ..golden.clone()
        };
        let unavailable = AdjustmentEvent {
            sun_calc: Some("night".into()),
            ..golden.clone()
        };

        let mut sched = TimeScheduler::new(SchedulerConfig {
            adjustment_times: vec![
                unavailable.clone(),
                later.clone(),
                golden.clone(),
                fixed.clone(),
                early.clone(),
            ],
            ..Default::default()
        });
        let st = test_sun_times();
        sched.sort_adjustment_times_with(&st, |_| 0);

        let brightness_order: Vec<u8> = sched
            .config
            .adjustment_times
            .iter()
            .map(|e| e.brightness)
            .collect();
        assert_eq!(brightness_order, vec![70, 60, 50, 40, 50]);
        // Original fallback time must remain unmodified
        assert_eq!(sched.config.adjustment_times[2].time, "10:59");

        let s = snap(1, 19, 44);
        assert_eq!(
            sched
                .get_current_event_with(&s, &st, |_| 0)
                .unwrap()
                .event
                .brightness,
            50
        );
        assert_eq!(
            sched
                .get_next_event_with(&s, &st, |_| 0)
                .unwrap()
                .event
                .brightness,
            40
        );
    }

    #[test]
    fn solar_offsets_agree_across_spring_dst_change() {
        // 2026-03-08T07:20:00-04:00 == 2026-03-08T11:20:00Z
        // DST spring forward in America/New_York happens at 2026-03-08T07:00:00Z
        // Subtracting 360 minutes gives 2026-03-08T05:20:00Z == 00:20:00-05:00 (20 minutes)
        let dst_switch_utc = date_to_unix_ms(2026, 3, 8, 7, 0, 0);
        let sunrise_utc = date_to_unix_ms(2026, 3, 8, 11, 20, 0);
        let st = SunTimes {
            sunrise: Some(sunrise_utc),
            ..SunTimes::default()
        };
        let tz_fn = |utc_ms: i64| if utc_ms < dst_switch_utc { -300 } else { -240 };

        let event = AdjustmentEvent {
            use_sun_calc: true,
            sun_calc: Some("sunrise".into()),
            offset: -360,
            ..Default::default()
        };
        assert_eq!(
            TimeScheduler::get_adjustment_minutes_with_times(&event, &st, tz_fn),
            Some(20)
        );

        let mut sched = TimeScheduler::new(SchedulerConfig {
            adjustment_times: vec![
                AdjustmentEvent {
                    time: "01:00".into(),
                    ..Default::default()
                },
                event.clone(),
            ],
            ..Default::default()
        });
        sched.sort_adjustment_times_with(&st, tz_fn);
        assert_eq!(sched.config.adjustment_times[0], event);

        let unknown = AdjustmentEvent {
            sun_calc: Some("unknown".into()),
            ..event
        };
        assert_eq!(
            TimeScheduler::get_adjustment_minutes_with_times(&unknown, &st, tz_fn),
            None
        );
    }

    #[test]
    fn single_valid_event_has_no_interval_to_interpolate() {
        let sched = TimeScheduler::new(SchedulerConfig {
            adjustment_times: vec![
                AdjustmentEvent {
                    use_sun_calc: true,
                    sun_calc: Some("night".into()),
                    brightness: 10,
                    ..Default::default()
                },
                AdjustmentEvent {
                    time: "08:00".into(),
                    brightness: 60,
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        assert!(sched
            .get_current_lerp_with(&snap(1, 12, 0), &test_sun_times(), |_| 0)
            .is_none());
    }

    #[test]
    fn animation_interpolates_across_midnight_and_skips_unavailable_solar_events() {
        let sched = TimeScheduler::new(SchedulerConfig {
            adjustment_times: vec![
                AdjustmentEvent {
                    use_sun_calc: true,
                    sun_calc: Some("night".into()),
                    brightness: 10,
                    ..Default::default()
                },
                AdjustmentEvent {
                    time: "00:30".into(),
                    brightness: 20,
                    ..Default::default()
                },
                AdjustmentEvent {
                    time: "23:30".into(),
                    brightness: 80,
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        assert_eq!(
            sched.get_current_lerp_with(&snap(1, 23, 45), &test_sun_times(), |_| 0),
            Some(LerpResult::Linked(65))
        );
    }

    #[test]
    fn transition_step_converges_smoothly() {
        let mut cur = 20;
        let mut steps = 0;
        while cur != 25 {
            let s = compute_transition_step(cur, 25, AdjustmentSpeed::Fast);
            cur = s.next_brightness;
            steps += 1;
            if s.done {
                break;
            }
        }
        assert_eq!(cur, 25);
        assert_eq!(steps, 3);
        let instant = compute_transition_step(10, 90, AdjustmentSpeed::Instant);
        assert_eq!(instant.next_brightness, 90);
        assert!(instant.done);
    }

    #[test]
    fn overnight_wraparound_and_midnight_deduplication() {
        let mut sched = TimeScheduler::new(SchedulerConfig {
            adjustment_times: vec![
                AdjustmentEvent {
                    time: "07:00".into(),
                    brightness: 80,
                    ..Default::default()
                },
                AdjustmentEvent {
                    time: "22:00".into(),
                    brightness: 20,
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        let st = SunTimes::default();
        let opts = TickOptions {
            instant: true,
            ..Default::default()
        };

        // At 22:00 on day 1, evening rule fires once
        let a1 = sched
            .evaluate_tick_with(&snap(1, 22, 0), &st, |_| 0, opts)
            .expect("22:00 rule should fire");
        assert_eq!(a1.event.event.brightness, 20);

        // At 00:30 on day 2, get_current_event_with wraps around to 22:00
        let cur = sched
            .get_current_event_with(&snap(2, 0, 30), &st, |_| 0)
            .expect("after midnight should wrap to 22:00");
        assert_eq!(cur.event.brightness, 20);
        assert_eq!(cur.minutes, 22 * 60);

        // Subsequent tick at 00:30 on day 2 does NOT re-fire the same evening rule
        assert!(sched
            .evaluate_tick_with(&snap(2, 0, 30), &st, |_| 0, opts)
            .is_none());

        // At 01:00 on day 2, LERP interpolates continuously across midnight (3h of 9h = 1/3)
        // 20 + (80 - 20) * (1/3) = 40
        assert_eq!(
            sched.get_current_lerp_with(&snap(2, 1, 0), &st, |_| 0),
            Some(LerpResult::Linked(40))
        );

        // At 07:00 on day 2, morning rule fires normally
        let a2 = sched
            .evaluate_tick_with(&snap(2, 7, 0), &st, |_| 0, opts)
            .expect("07:00 morning rule should fire after overnight wrap");
        assert_eq!(a2.event.event.brightness, 80);
    }

    #[test]
    fn solar_offsets_agree_across_fall_dst_change() {
        // 2026-11-01T06:00:00Z is DST fall-back in America/New_York (-240 -> -300)
        let dst_switch_utc = date_to_unix_ms(2026, 11, 1, 6, 0, 0);
        // Sunrise at 2026-11-01T11:30:00Z == 06:30:00-05:00
        let sunrise_utc = date_to_unix_ms(2026, 11, 1, 11, 30, 0);
        let st = SunTimes {
            sunrise: Some(sunrise_utc),
            ..SunTimes::default()
        };
        let tz_fn = |utc_ms: i64| if utc_ms < dst_switch_utc { -240 } else { -300 };

        // Subtracting 390 minutes -> 2026-11-01T05:00:00Z == 01:00:00-04:00 (60 minutes)
        let event = AdjustmentEvent {
            use_sun_calc: true,
            sun_calc: Some("sunrise".into()),
            offset: -390,
            ..Default::default()
        };
        assert_eq!(
            TimeScheduler::get_adjustment_minutes_with_times(&event, &st, tz_fn),
            Some(60)
        );
    }

    #[test]
    fn solar_cache_invalidates_on_coordinate_and_day_changes() {
        let mut sched = TimeScheduler::new(SchedulerConfig {
            adjustment_times: vec![AdjustmentEvent {
                use_sun_calc: true,
                sun_calc: Some("sunrise".into()),
                brightness: 75,
                ..Default::default()
            }],
            adjustment_time_latitude: 51.5,
            adjustment_time_longitude: -0.1,
            ..Default::default()
        });

        let day1 = snap(1, 12, 0);
        assert!(sched.sun_times_cache.is_none());
        let a1 = sched
            .evaluate_tick(&day1, true, true, false, false)
            .unwrap();
        let cache1 = sched.sun_times_cache.expect("solar cache should populate");

        // Same day & coords reuses cache
        let _ = sched.evaluate_tick(&snap(1, 12, 5), false, true, false, false);
        assert_eq!(
            sched.sun_times_cache.unwrap().julian_cycle_bits,
            cache1.julian_cycle_bits
        );

        // Mutating longitude invalidates cache automatically
        sched.config.adjustment_time_longitude = -74.0;
        let a2 = sched
            .evaluate_tick(&day1, true, true, false, false)
            .unwrap();
        assert_ne!(a1.event.minutes, a2.event.minutes);

        // Crossing to another day invalidates cache
        let day15 = snap(15, 12, 0);
        let _ = sched.evaluate_tick(&day15, true, true, false, false);
        assert_ne!(
            sched.sun_times_cache.unwrap().julian_cycle_bits,
            cache1.julian_cycle_bits
        );
    }

    #[test]
    fn fixed_time_and_paused_ticks_skip_solar_cache() {
        let mut sched = TimeScheduler::new(SchedulerConfig {
            adjustment_times: vec![AdjustmentEvent {
                time: "09:00".into(),
                brightness: 70,
                ..Default::default()
            }],
            adjustment_time_latitude: 51.5,
            adjustment_time_longitude: -0.1,
            ..Default::default()
        });

        assert!(sched
            .evaluate_tick(&snap(1, 10, 0), false, true, true, false)
            .is_none());
        assert!(sched.sun_times_cache.is_none());

        let action = sched
            .evaluate_tick(&snap(1, 10, 0), false, true, false, false)
            .unwrap();
        assert_eq!(action.event.event.brightness, 70);
        assert!(sched.sun_times_cache.is_none());
    }

    #[test]
    fn wake_catchup_respects_window_and_overnight_elapsed() {
        let mut sched = TimeScheduler::new(SchedulerConfig {
            adjustment_times: vec![
                AdjustmentEvent {
                    time: "07:00".into(),
                    brightness: 85,
                    ..Default::default()
                },
                AdjustmentEvent {
                    time: "20:00".into(),
                    brightness: 30,
                    ..Default::default()
                },
            ],
            check_time_at_startup_after_sleep: true,
            ..Default::default()
        });

        // Wake at 21:15 (75 min after 20:00) within 120 min window -> applies 30%
        let hit = sched.on_resume_after_sleep_with_tz(&snap(1, 21, 15), |_| 0, 120);
        assert_eq!(hit.unwrap().event.event.brightness, 30);

        // Wake at 21:15 with 60 min window -> outside window -> None
        let miss = sched.on_resume_after_sleep_with_tz(&snap(1, 21, 15), |_| 0, 60);
        assert!(miss.is_none());

        // Wake at 00:30 (270 min after 20:00 overnight) with 300 min window -> applies 30%
        let overnight_hit = sched.on_resume_after_sleep_with_tz(&snap(2, 0, 30), |_| 0, 300);
        assert_eq!(overnight_hit.unwrap().event.event.brightness, 30);

        // Wake at 00:30 with 120 min window -> outside window -> None
        let overnight_miss = sched.on_resume_after_sleep_with_tz(&snap(2, 0, 30), |_| 0, 120);
        assert!(overnight_miss.is_none());
    }

    #[test]
    fn equal_minute_tie_breaking_matches_prior_semantics() {
        let sched = TimeScheduler::new(SchedulerConfig {
            adjustment_times: vec![
                AdjustmentEvent {
                    time: "08:00".into(),
                    brightness: 10,
                    ..Default::default()
                },
                AdjustmentEvent {
                    time: "08:00".into(),
                    brightness: 20,
                    ..Default::default()
                },
                AdjustmentEvent {
                    time: "18:00".into(),
                    brightness: 30,
                    ..Default::default()
                },
                AdjustmentEvent {
                    time: "18:00".into(),
                    brightness: 40,
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        let st = SunTimes::default();
        // `current` picks the LAST event with minutes <= now
        assert_eq!(
            sched
                .get_current_event_with(&snap(1, 9, 0), &st, |_| 0)
                .unwrap()
                .event
                .brightness,
            20
        );
        // `next` picks the FIRST event with minutes > now
        assert_eq!(
            sched
                .get_next_event_with(&snap(1, 9, 0), &st, |_| 0)
                .unwrap()
                .event
                .brightness,
            30
        );
    }

    #[test]
    fn arbitration_modes_handle_all_sensor_and_schedule_combinations() {
        assert_eq!(
            arbitrate_automation_target(
                ArbitrationMode::LightSensorWithScheduleFallback,
                Some(70),
                Some(40)
            ),
            Some(70)
        );
        assert_eq!(
            arbitrate_automation_target(
                ArbitrationMode::LightSensorWithScheduleFallback,
                None,
                Some(40)
            ),
            Some(40)
        );
        assert_eq!(
            arbitrate_automation_target(
                ArbitrationMode::ScheduleOverridesLightSensor,
                Some(70),
                Some(40)
            ),
            Some(40)
        );
        assert_eq!(
            arbitrate_automation_target(
                ArbitrationMode::ScheduleOverridesLightSensor,
                Some(70),
                None
            ),
            Some(70)
        );
        assert_eq!(
            arbitrate_automation_target(
                ArbitrationMode::ScheduleCapsLightSensor,
                Some(70),
                Some(40)
            ),
            Some(40)
        );
        assert_eq!(
            arbitrate_automation_target(
                ArbitrationMode::ScheduleCapsLightSensor,
                Some(25),
                Some(40)
            ),
            Some(25)
        );
        assert_eq!(
            arbitrate_automation_target(ArbitrationMode::ScheduleCapsLightSensor, None, Some(40)),
            Some(40)
        );
    }
}
