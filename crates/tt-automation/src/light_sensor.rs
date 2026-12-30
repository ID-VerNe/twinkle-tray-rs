//! Ambient light sensor framework, lux-to-brightness curves, hysteresis, smoothing,
//! deterministic [`FakeLightSensor`], and Windows COM [`WindowsAmbientLightSensor`].
//!
//! Parity targets:
//! - `src/light-sensor/light-sensor.utilts.js`
//! - `src/light-sensor/light-sensor.js`
//! - `src/light-sensor/sensors/windows-ambient-light-sensor.js`
//! - `src/light-sensor/sensors/fake-light-sensor.js`
//! - `tests/light-sensor.test.cjs`

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

/// Errors produced by ambient light sensor backends.
#[derive(Debug, Clone, PartialEq)]
pub enum SensorError {
    /// No compatible ambient light sensor hardware is present.
    Unavailable,
    /// Access to the sensor was denied by OS privacy settings.
    PermissionDenied,
    /// The sensor is disconnected.
    Disconnected,
    /// The sensor returned a non-finite or negative reading.
    InvalidReading(f64),
    /// Platform/COM call failed.
    ReadFailed(String),
}

impl std::fmt::Display for SensorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable => write!(f, "ambient light sensor unavailable"),
            Self::PermissionDenied => write!(f, "ambient light sensor permission denied"),
            Self::Disconnected => write!(f, "ambient light sensor disconnected"),
            Self::InvalidReading(v) => write!(f, "invalid lux reading: {v}"),
            Self::ReadFailed(msg) => write!(f, "ambient light sensor read failed: {msg}"),
        }
    }
}

impl std::error::Error for SensorError {}

/// Supported light sensor backend kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SensorKind {
    #[default]
    Fake,
    Windows,
    Yocto,
}

/// Control point for a piecewise-linear lux-to-brightness curve.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LuxCurvePoint {
    pub lux: f64,
    pub brightness: f64,
}

/// Piecewise-linear mapping from ambient lux to display brightness (`0..=100`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LuxCurve {
    pub points: Vec<LuxCurvePoint>,
}

impl LuxCurve {
    /// Standard two-point linear curve matching `getBrightnessFromLux(lux, minLux, maxLux)`.
    pub fn linear(min_lux: f64, max_lux: f64) -> Self {
        Self {
            points: vec![
                LuxCurvePoint {
                    lux: min_lux,
                    brightness: 0.0,
                },
                LuxCurvePoint {
                    lux: max_lux,
                    brightness: 100.0,
                },
            ],
        }
    }

    /// Evaluate the curve at `lux`, clamped to `min_brightness..=max_brightness`.
    pub fn evaluate(&self, lux: f64, min_brightness: u8, max_brightness: u8) -> u8 {
        get_brightness_from_curve(lux, &self.points, min_brightness, max_brightness)
    }
}

/// Exact parity with `getBrightnessFromLux(lux, minLux = 5, maxLux = 250)`.
pub fn get_brightness_from_lux(lux: f64, min_lux: f64, max_lux: f64) -> u8 {
    let span = max_lux - min_lux;
    if !span.is_finite() || span <= 0.0 || !lux.is_finite() {
        return 0;
    }
    (((lux - min_lux) / span) * 100.0).clamp(0.0, 100.0).round() as u8
}

/// Evaluate ambient `lux` against bounded `[min_lux, max_lux]` and `[min_brightness, max_brightness]`
/// using [`LuxCurve::linear`].
///
/// - When `lux`, `min_lux`, or `max_lux` is non-finite, or `min_lux >= max_lux`, returns clamped
///   `min_brightness` without dividing by zero.
pub fn get_brightness_from_lux_bounds(
    lux: f64,
    min_lux: f64,
    max_lux: f64,
    min_brightness: u8,
    max_brightness: u8,
) -> u8 {
    let lo = min_brightness.min(100);
    let hi = max_brightness.min(100).max(lo);
    if !lux.is_finite() || !min_lux.is_finite() || !max_lux.is_finite() || max_lux <= min_lux {
        return lo;
    }
    LuxCurve::linear(min_lux, max_lux).evaluate(lux, lo, hi)
}

/// Build preview points `(lux, brightness)` for the active bounded lux ramp across `0.0..=max_lux`
/// matching [`get_brightness_from_lux_bounds`].
pub fn build_lux_preview_points(
    min_lux: f64,
    max_lux: f64,
    min_brightness: u8,
    max_brightness: u8,
) -> Vec<(f64, u8)> {
    let lo = min_brightness.min(100);
    let hi = max_brightness.min(100).max(lo);
    let safe_max = if max_lux.is_finite() && max_lux > 0.0 {
        max_lux
    } else {
        1.0
    };

    if !min_lux.is_finite() || !max_lux.is_finite() || max_lux <= min_lux || lo == hi {
        return vec![(0.0, lo), (safe_max, lo)];
    }

    let span = max_lux - min_lux;
    let ramp_start = (min_lux + (lo as f64 / 100.0) * span).clamp(0.0, safe_max);
    let ramp_end = (min_lux + (hi as f64 / 100.0) * span).clamp(ramp_start, safe_max);

    let mut pts: Vec<(f64, u8)> = Vec::with_capacity(4);
    let push_pt = |pts: &mut Vec<(f64, u8)>, x: f64, y: u8| {
        if let Some(last) = pts.last_mut() {
            if (last.0 - x).abs() <= f64::EPSILON {
                last.1 = y;
                return;
            }
        }
        pts.push((x, y));
    };

    let y_at_zero = get_brightness_from_lux_bounds(0.0, min_lux, max_lux, lo, hi);
    push_pt(&mut pts, 0.0, y_at_zero);
    if ramp_start > 0.0 && ramp_start < safe_max {
        push_pt(&mut pts, ramp_start, lo);
    }
    if ramp_end > ramp_start && ramp_end < safe_max {
        push_pt(&mut pts, ramp_end, hi);
    }
    let y_at_max = get_brightness_from_lux_bounds(safe_max, min_lux, max_lux, lo, hi);
    push_pt(&mut pts, safe_max, y_at_max);

    if pts.len() < 2 {
        pts.push((safe_max, y_at_max));
    }
    pts
}

/// Evaluate ambient `lux` using a persisted `(lux, brightness)` curve clamped to
/// `[min_brightness, max_brightness]`.
///
/// Falls back to [`get_brightness_from_lux_bounds`] when `curve` has fewer than 2 valid points
/// so legacy configs without a custom curve remain backward compatible.
pub fn evaluate_light_sensor_curve(
    lux: f64,
    curve: &[(f64, u8)],
    min_lux: f64,
    max_lux: f64,
    min_brightness: u8,
    max_brightness: u8,
) -> u8 {
    let points: Vec<LuxCurvePoint> = curve
        .iter()
        .filter(|(l, _)| l.is_finite() && *l >= 0.0)
        .map(|&(l, b)| LuxCurvePoint {
            lux: l,
            brightness: b.min(100) as f64,
        })
        .collect();
    if points.len() >= 2 {
        get_brightness_from_curve(lux, &points, min_brightness, max_brightness)
    } else {
        get_brightness_from_lux_bounds(lux, min_lux, max_lux, min_brightness, max_brightness)
    }
}

/// Build sorted, brightness-clamped `(lux, brightness)` preview points for the sparkline from
/// the active `curve`. Falls back to [`build_lux_preview_points`] when `curve` has fewer than 2
/// valid points.
pub fn build_curve_preview_points(
    curve: &[(f64, u8)],
    min_lux: f64,
    max_lux: f64,
    min_brightness: u8,
    max_brightness: u8,
) -> Vec<(f64, u8)> {
    let lo = min_brightness.min(100);
    let hi = max_brightness.min(100).max(lo);
    let mut pts: Vec<(f64, u8)> = curve
        .iter()
        .filter(|(l, _)| l.is_finite() && *l >= 0.0)
        .map(|&(l, b)| (l, b.clamp(lo, hi)))
        .collect();
    if pts.len() < 2 {
        return build_lux_preview_points(min_lux, max_lux, lo, hi);
    }
    pts.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    pts
}

/// Piecewise-linear curve interpolation with min/max brightness clamping.
pub fn get_brightness_from_curve(
    lux: f64,
    points: &[LuxCurvePoint],
    min_brightness: u8,
    max_brightness: u8,
) -> u8 {
    let lo = min_brightness.min(100) as f64;
    let hi = max_brightness.min(100).max(min_brightness.min(100)) as f64;

    if !lux.is_finite() || points.is_empty() {
        return lo.round() as u8;
    }
    if points.len() == 1 {
        return points[0].brightness.clamp(lo, hi).round() as u8;
    }

    let mut sorted = points.to_vec();
    sorted.sort_by(|a, b| {
        a.lux
            .partial_cmp(&b.lux)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    if lux <= sorted[0].lux {
        return sorted[0].brightness.clamp(lo, hi).round() as u8;
    }
    if let Some(last) = sorted.last() {
        if lux >= last.lux {
            return last.brightness.clamp(lo, hi).round() as u8;
        }
    }

    for pair in sorted.windows(2) {
        let a = pair[0];
        let b = pair[1];
        if lux >= a.lux && lux <= b.lux {
            let span = b.lux - a.lux;
            if span <= 0.0 {
                return b.brightness.clamp(lo, hi).round() as u8;
            }
            let t = (lux - a.lux) / span;
            let val = a.brightness + (b.brightness - a.brightness) * t;
            return val.clamp(lo, hi).round() as u8;
        }
    }

    lo.round() as u8
}

/// Per-monitor ambient light sensor settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorSensorSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_min_lux")]
    pub min_lux: f64,
    #[serde(default = "default_max_lux")]
    pub max_lux: f64,
    #[serde(default)]
    pub min_brightness: u8,
    #[serde(default = "default_max_brightness")]
    pub max_brightness: u8,
    #[serde(default)]
    pub curve: Option<Vec<LuxCurvePoint>>,
    /// Deadband in percent: suppress updates smaller than this threshold once a value is set.
    #[serde(default)]
    pub hysteresis_percent: u8,
}

fn default_min_lux() -> f64 {
    5.0
}
fn default_max_lux() -> f64 {
    250.0
}
fn default_max_brightness() -> u8 {
    100
}

impl Default for MonitorSensorSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            min_lux: default_min_lux(),
            max_lux: default_max_lux(),
            min_brightness: 0,
            max_brightness: 100,
            curve: None,
            hysteresis_percent: 0,
        }
    }
}

impl MonitorSensorSettings {
    pub fn compute_brightness(&self, lux: f64) -> Option<u8> {
        if !self.enabled {
            return None;
        }
        if let Some(points) = &self.curve {
            if points.len() >= 2 {
                return Some(get_brightness_from_curve(
                    lux,
                    points,
                    self.min_brightness,
                    self.max_brightness,
                ));
            }
        }
        if self.max_lux - self.min_lux <= 0.0 {
            return None;
        }
        let raw = get_brightness_from_lux(lux, self.min_lux, self.max_lux);
        Some(raw.clamp(self.min_brightness.min(100), self.max_brightness.min(100)))
    }
}

/// Top-level light sensor configuration matching `src/light-sensor/light-sensor.js`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LightSensorConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub active: SensorKind,
    #[serde(default = "default_poll_interval")]
    pub sensor_polling_interval_secs: u64,
    #[serde(default = "default_fake_lux")]
    pub fake_overridden_lux: f64,
    #[serde(default = "default_smoothing_window")]
    pub smoothing_window: usize,
    #[serde(default)]
    pub monitor_settings: BTreeMap<String, MonitorSensorSettings>,
}

fn default_poll_interval() -> u64 {
    10
}
fn default_fake_lux() -> f64 {
    50.0
}
fn default_smoothing_window() -> usize {
    1
}

impl Default for LightSensorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            active: SensorKind::Fake,
            sensor_polling_interval_secs: default_poll_interval(),
            fake_overridden_lux: default_fake_lux(),
            smoothing_window: default_smoothing_window(),
            monitor_settings: BTreeMap::new(),
        }
    }
}

/// Apply lux reading across monitors with per-monitor range, hysteresis, and returning-monitor
/// detection (matching `applyMonitorBrightnessFromLux` in `light-sensor.utilts.js`).
///
/// `monitors` maps `monitor_key -> monitor_id`.
/// Returns `(updates_to_apply, rebuilt_previous_levels)`.
pub fn apply_monitor_brightness_from_lux(
    lux: f64,
    monitors: &BTreeMap<String, String>,
    monitor_settings: &BTreeMap<String, MonitorSensorSettings>,
    previous_levels: Option<&BTreeMap<String, u8>>,
) -> (Vec<(String, u8)>, BTreeMap<String, u8>) {
    let mut updates = Vec::new();
    let mut levels = BTreeMap::new();

    for (key, monitor_id) in monitors {
        let Some(setting) = monitor_settings.get(key) else {
            continue;
        };
        let Some(brightness) = setting.compute_brightness(lux) else {
            continue;
        };

        let prev = previous_levels.and_then(|m| m.get(monitor_id).copied());
        let should_write = match prev {
            None => true,
            Some(old) if old == brightness => false,
            Some(old) if setting.hysteresis_percent > 0 => {
                (old as i16 - brightness as i16).unsigned_abs() >= setting.hysteresis_percent as u16
            }
            Some(_) => true,
        };

        if should_write {
            updates.push((monitor_id.clone(), brightness));
            levels.insert(monitor_id.clone(), brightness);
        } else if let Some(old) = prev {
            levels.insert(monitor_id.clone(), old);
        }
    }

    (updates, levels)
}

/// Sliding-window average / debounce smoother for raw lux readings.
#[derive(Debug, Clone)]
pub struct LuxSmoother {
    capacity: usize,
    samples: VecDeque<f64>,
}

impl LuxSmoother {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            samples: VecDeque::with_capacity(capacity.max(1)),
        }
    }

    pub fn push(&mut self, lux: f64) -> Option<f64> {
        if !lux.is_finite() || lux < 0.0 {
            return None;
        }
        if self.samples.len() == self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(lux);
        Some(self.average())
    }

    pub fn average(&self) -> f64 {
        if self.samples.is_empty() {
            return 0.0;
        }
        self.samples.iter().sum::<f64>() / (self.samples.len() as f64)
    }

    pub fn reset(&mut self) {
        self.samples.clear();
    }
}

/// Backend trait implemented by hardware and fake ambient light sensors.
pub trait LightSensorBackend {
    fn kind(&self) -> SensorKind;
    fn is_available(&self) -> bool;
    fn sensor_count(&self) -> usize;
    fn read_lux(&mut self) -> Result<f64, SensorError>;
}

/// Deterministic fake ambient light sensor for testing and demos.
#[derive(Debug, Clone)]
pub struct FakeLightSensor {
    available: bool,
    current_lux: f64,
    sequence: VecDeque<f64>,
}

impl FakeLightSensor {
    pub fn new(initial_lux: f64) -> Self {
        Self {
            available: true,
            current_lux: initial_lux,
            sequence: VecDeque::new(),
        }
    }

    /// Queue readings to return sequentially before falling back to `current_lux`.
    pub fn push_sequence(&mut self, readings: impl IntoIterator<Item = f64>) {
        self.sequence.extend(readings);
    }
}

impl Default for FakeLightSensor {
    fn default() -> Self {
        Self::new(50.0)
    }
}

impl LightSensorBackend for FakeLightSensor {
    fn kind(&self) -> SensorKind {
        SensorKind::Fake
    }

    fn is_available(&self) -> bool {
        self.available
    }

    fn sensor_count(&self) -> usize {
        if self.available {
            1
        } else {
            0
        }
    }

    fn read_lux(&mut self) -> Result<f64, SensorError> {
        if !self.available {
            return Err(SensorError::Unavailable);
        }
        let val = self.sequence.pop_front().unwrap_or(self.current_lux);
        if !val.is_finite() || val < 0.0 {
            return Err(SensorError::InvalidReading(val));
        }
        self.current_lux = val;
        Ok(val)
    }
}

/// Real Windows Ambient Light Sensor backend using `ISensorManager` COM APIs.
///
/// Gracefully returns [`SensorError::Unavailable`] on desktops without hardware sensors.
#[cfg(windows)]
pub struct WindowsAmbientLightSensor {
    last_count: usize,
}

#[cfg(windows)]
impl WindowsAmbientLightSensor {
    pub fn new() -> Self {
        Self { last_count: 0 }
    }

    /// Reads lux assuming COM is already initialized on the calling thread
    /// (e.g. a dedicated MTA worker thread initialized once with `COINIT_MULTITHREADED`).
    pub fn read_lux_in_mta(&mut self) -> Result<f64, SensorError> {
        match Self::read_windows_lux_initialized() {
            Ok((lux, count)) => {
                self.last_count = count;
                Ok(lux)
            }
            Err(err) => {
                self.last_count = 0;
                Err(err)
            }
        }
    }

    fn read_windows_lux_initialized() -> Result<(f64, usize), SensorError> {
        use windows::Win32::Devices::Sensors::{
            ISensorManager, SensorManager, SENSOR_DATA_TYPE_LIGHT_LEVEL_LUX,
            SENSOR_TYPE_AMBIENT_LIGHT,
        };
        use windows::Win32::Foundation::E_ACCESSDENIED;
        use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
        use windows::Win32::System::Variant::{VT_I4, VT_R4, VT_R8, VT_UI4};

        let map_access_or = |err: windows::core::Error, fallback: SensorError| -> SensorError {
            if err.code() == E_ACCESSDENIED {
                SensorError::PermissionDenied
            } else {
                fallback
            }
        };

        unsafe {
            let manager: ISensorManager =
                CoCreateInstance(&SensorManager, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| map_access_or(e, SensorError::Unavailable))?;

            let collection = manager
                .GetSensorsByType(&SENSOR_TYPE_AMBIENT_LIGHT)
                .map_err(|e| map_access_or(e, SensorError::Unavailable))?;

            let count = collection
                .GetCount()
                .map_err(|e| map_access_or(e, SensorError::Unavailable))?;
            if count == 0 {
                return Err(SensorError::Unavailable);
            }

            let sensor = collection.GetAt(0).map_err(|e| {
                let msg = format!("GetAt(0): {e}");
                map_access_or(e, SensorError::ReadFailed(msg))
            })?;

            let report = sensor.GetData().map_err(|e| {
                let msg = format!("GetData: {e}");
                map_access_or(e, SensorError::ReadFailed(msg))
            })?;

            let value = report
                .GetSensorValue(&SENSOR_DATA_TYPE_LIGHT_LEVEL_LUX)
                .map_err(|e| {
                    let msg = format!("GetSensorValue: {e}");
                    map_access_or(e, SensorError::ReadFailed(msg))
                })?;

            let raw = &value.as_raw().Anonymous.Anonymous;
            let lux = match raw.vt {
                x if x == VT_R4.0 => raw.Anonymous.fltVal as f64,
                x if x == VT_R8.0 => raw.Anonymous.dblVal,
                x if x == VT_UI4.0 => raw.Anonymous.ulVal as f64,
                x if x == VT_I4.0 => raw.Anonymous.lVal as f64,
                other => {
                    return Err(SensorError::ReadFailed(format!(
                        "unsupported PROPVARIANT vt={other}"
                    )));
                }
            };

            if !lux.is_finite() || lux < 0.0 {
                return Err(SensorError::InvalidReading(lux));
            }

            Ok((lux, count as usize))
        }
    }

    fn read_windows_lux() -> Result<(f64, usize), SensorError> {
        use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let should_uninit = hr.is_ok();
            if hr.is_err() && hr != RPC_E_CHANGED_MODE {
                return Err(SensorError::ReadFailed(format!(
                    "CoInitializeEx failed: {hr:?}"
                )));
            }

            let result = Self::read_windows_lux_initialized();

            if should_uninit {
                CoUninitialize();
            }
            result
        }
    }
}

#[cfg(windows)]
impl Default for WindowsAmbientLightSensor {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
impl LightSensorBackend for WindowsAmbientLightSensor {
    fn kind(&self) -> SensorKind {
        SensorKind::Windows
    }

    fn is_available(&self) -> bool {
        match Self::read_windows_lux() {
            Ok((_, count)) => {
                let _ = count;
                true
            }
            Err(_) => false,
        }
    }

    fn sensor_count(&self) -> usize {
        self.last_count
    }

    fn read_lux(&mut self) -> Result<f64, SensorError> {
        match Self::read_windows_lux() {
            Ok((lux, count)) => {
                self.last_count = count;
                Ok(lux)
            }
            Err(err) => {
                self.last_count = 0;
                Err(err)
            }
        }
    }
}

#[cfg(not(windows))]
pub struct WindowsAmbientLightSensor;

#[cfg(not(windows))]
impl WindowsAmbientLightSensor {
    pub fn new() -> Self {
        Self
    }

    pub fn read_lux_in_mta(&mut self) -> Result<f64, SensorError> {
        Err(SensorError::Unavailable)
    }
}

#[derive(Default)]
struct SensorWorkerState {
    pending_kind: Option<SensorKind>,
    shutdown: bool,
}

/// Dedicated background ambient light sensor polling worker.
///
/// Initializes COM once with `COINIT_MULTITHREADED` on Windows and deduplicates
/// in-flight poll requests so slow hardware sensor reads never pile up or block
/// the UI thread.
pub struct LightSensorWorker {
    shared: Arc<(Mutex<SensorWorkerState>, Condvar)>,
    in_flight: Arc<AtomicBool>,
    rx: Mutex<Receiver<Result<f64, SensorError>>>,
    handle: Option<JoinHandle<()>>,
}

impl LightSensorWorker {
    /// Starts the background polling thread using the real Windows COM sensor
    /// (for [`SensorKind::Windows`]) and [`FakeLightSensor`] (for [`SensorKind::Fake`]).
    pub fn start(on_reading: Option<Box<dyn Fn() + Send + 'static>>) -> Self {
        let mut win_sensor = WindowsAmbientLightSensor::new();
        let mut fake_sensor = FakeLightSensor::new(220.0);
        Self::start_with_reader(
            Box::new(move |kind| match kind {
                SensorKind::Fake => fake_sensor.read_lux(),
                SensorKind::Windows | SensorKind::Yocto => win_sensor.read_lux_in_mta(),
            }),
            on_reading,
        )
    }

    /// Starts the background polling thread with a custom reader closure (used in tests).
    pub fn start_with_reader(
        mut reader: Box<dyn FnMut(SensorKind) -> Result<f64, SensorError> + Send + 'static>,
        on_reading: Option<Box<dyn Fn() + Send + 'static>>,
    ) -> Self {
        let shared = Arc::new((Mutex::new(SensorWorkerState::default()), Condvar::new()));
        let in_flight = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<Result<f64, SensorError>>();

        let worker_shared = shared.clone();
        let worker_in_flight = in_flight.clone();
        let handle = thread::Builder::new()
            .name("tt-light-sensor".into())
            .spawn(move || {
                #[cfg(windows)]
                let com_initialized = unsafe {
                    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
                    CoInitializeEx(None, COINIT_MULTITHREADED).is_ok()
                };

                let (lock, cv) = &*worker_shared;
                loop {
                    let kind = {
                        let Ok(mut state) = lock.lock() else {
                            break;
                        };
                        loop {
                            if state.shutdown {
                                break None;
                            }
                            if let Some(k) = state.pending_kind.take() {
                                break Some(k);
                            }
                            let Ok(guard) = cv.wait(state) else {
                                break None;
                            };
                            state = guard;
                        }
                    };

                    let Some(kind) = kind else {
                        break;
                    };

                    let reading = reader(kind);
                    worker_in_flight.store(false, Ordering::Release);
                    let _ = tx.send(reading);
                    if let Some(cb) = on_reading.as_ref() {
                        cb();
                    }
                }

                worker_in_flight.store(false, Ordering::Release);

                #[cfg(windows)]
                if com_initialized {
                    unsafe {
                        windows::Win32::System::Com::CoUninitialize();
                    }
                }
            })
            .ok();

        Self {
            shared,
            in_flight,
            rx: Mutex::new(rx),
            handle,
        }
    }

    /// Requests a non-blocking sensor poll on the background thread.
    ///
    /// Returns `true` if a new poll was scheduled, or `false` if a poll is already
    /// in flight (deduplicated) or the worker is shutting down.
    pub fn request_poll(&self, kind: SensorKind) -> bool {
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }
        let (lock, cv) = &*self.shared;
        if let Ok(mut state) = lock.lock() {
            if state.shutdown {
                self.in_flight.store(false, Ordering::Release);
                return false;
            }
            state.pending_kind = Some(kind);
            cv.notify_one();
            true
        } else {
            self.in_flight.store(false, Ordering::Release);
            false
        }
    }

    /// Non-blocking check for the next completed sensor reading or error.
    pub fn try_recv(&self) -> Option<Result<f64, SensorError>> {
        self.rx.lock().ok().and_then(|rx| rx.try_recv().ok())
    }

    /// Stops the background polling thread and joins it cleanly.
    pub fn shutdown(&mut self) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut state) = lock.lock() {
            state.shutdown = true;
            state.pending_kind = None;
            cv.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for LightSensorWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(not(windows))]
impl Default for WindowsAmbientLightSensor {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(windows))]
impl LightSensorBackend for WindowsAmbientLightSensor {
    fn kind(&self) -> SensorKind {
        SensorKind::Windows
    }

    fn is_available(&self) -> bool {
        false
    }

    fn sensor_count(&self) -> usize {
        0
    }

    fn read_lux(&mut self) -> Result<f64, SensorError> {
        Err(SensorError::Unavailable)
    }
}

/// High-level controller combining a sensor backend, smoother, and per-monitor state tracking.
pub struct LightSensorController {
    pub config: LightSensorConfig,
    smoother: LuxSmoother,
    last_applied_levels: Option<BTreeMap<String, u8>>,
    current_lux: Option<f64>,
}

impl LightSensorController {
    pub fn new(config: LightSensorConfig) -> Self {
        let window = config.smoothing_window;
        Self {
            config,
            smoother: LuxSmoother::new(window),
            last_applied_levels: None,
            current_lux: None,
        }
    }

    pub fn current_lux(&self) -> Option<f64> {
        self.current_lux
    }

    pub fn reset(&mut self) {
        self.smoother.reset();
        self.last_applied_levels = None;
        self.current_lux = None;
    }

    /// Poll `backend` once and return brightness updates for monitors whose target changed.
    pub fn poll(
        &mut self,
        backend: &mut dyn LightSensorBackend,
        monitors: &BTreeMap<String, String>,
    ) -> Result<Vec<(String, u8)>, SensorError> {
        if !self.config.enabled {
            return Ok(Vec::new());
        }
        let raw_lux = backend.read_lux()?;
        Ok(self.apply_lux(raw_lux, monitors))
    }

    /// Feed a known lux reading through smoothing, curves, and hysteresis tracking.
    pub fn apply_lux(
        &mut self,
        raw_lux: f64,
        monitors: &BTreeMap<String, String>,
    ) -> Vec<(String, u8)> {
        if !self.config.enabled {
            return Vec::new();
        }
        let Some(smoothed) = self.smoother.push(raw_lux) else {
            return Vec::new();
        };
        self.current_lux = Some(smoothed);

        let (updates, levels) = apply_monitor_brightness_from_lux(
            smoothed,
            monitors,
            &self.config.monitor_settings,
            self.last_applied_levels.as_ref(),
        );
        self.last_applied_levels = Some(levels);
        updates
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_monitor_settings() -> BTreeMap<String, MonitorSensorSettings> {
        let mut m = BTreeMap::new();
        m.insert(
            "normal".into(),
            MonitorSensorSettings {
                enabled: true,
                min_lux: 5.0,
                max_lux: 250.0,
                ..Default::default()
            },
        );
        m.insert(
            "wide".into(),
            MonitorSensorSettings {
                enabled: true,
                min_lux: 0.0,
                max_lux: 600.0,
                ..Default::default()
            },
        );
        m
    }

    #[test]
    fn filters_repeated_brightness_values_using_each_display_lux_range() {
        let mut monitors = BTreeMap::new();
        monitors.insert("normal".into(), "A".into());
        monitors.insert("wide".into(), "B".into());
        let settings = default_monitor_settings();

        let (u1, prev) = apply_monitor_brightness_from_lux(300.0, &monitors, &settings, None);
        let (u2, prev) =
            apply_monitor_brightness_from_lux(450.0, &monitors, &settings, Some(&prev));
        let (u3, _) = apply_monitor_brightness_from_lux(451.0, &monitors, &settings, Some(&prev));

        let mut all = Vec::new();
        all.extend(u1);
        all.extend(u2);
        all.extend(u3);
        assert_eq!(
            all,
            vec![("A".into(), 100), ("B".into(), 50), ("B".into(), 75)]
        );
    }

    #[test]
    fn applies_unchanged_reading_when_displays_become_available() {
        let settings = default_monitor_settings();
        let mut all = Vec::new();

        let m_empty = BTreeMap::new();
        let (u, prev) = apply_monitor_brightness_from_lux(5.0, &m_empty, &settings, None);
        all.extend(u);

        let mut m_a = BTreeMap::new();
        m_a.insert("normal".into(), "A".into());
        let (u, prev) = apply_monitor_brightness_from_lux(5.0, &m_a, &settings, Some(&prev));
        all.extend(u);

        let mut m_ab = BTreeMap::new();
        m_ab.insert("normal".into(), "A".into());
        m_ab.insert("wide".into(), "B".into());
        let (u, prev) = apply_monitor_brightness_from_lux(5.0, &m_ab, &settings, Some(&prev));
        all.extend(u);

        let mut m_b = BTreeMap::new();
        m_b.insert("wide".into(), "B".into());
        let (u, prev) = apply_monitor_brightness_from_lux(5.0, &m_b, &settings, Some(&prev));
        all.extend(u);

        let (u, _) = apply_monitor_brightness_from_lux(5.0, &m_ab, &settings, Some(&prev));
        all.extend(u);

        assert_eq!(all, vec![("A".into(), 0), ("B".into(), 1), ("A".into(), 0)]);
    }

    #[test]
    fn rechecks_configured_range_at_constant_lux() {
        let mut settings = default_monitor_settings();
        let mut monitors = BTreeMap::new();
        monitors.insert("wide".into(), "B".into());
        let mut all = Vec::new();

        let (u, prev) = apply_monitor_brightness_from_lux(300.0, &monitors, &settings, None);
        all.extend(u);

        settings.get_mut("wide").unwrap().max_lux = 400.0;
        let (u, prev) = apply_monitor_brightness_from_lux(300.0, &monitors, &settings, Some(&prev));
        all.extend(u);

        settings.get_mut("wide").unwrap().enabled = false;
        let (u, prev) = apply_monitor_brightness_from_lux(300.0, &monitors, &settings, Some(&prev));
        all.extend(u);

        settings.get_mut("wide").unwrap().enabled = true;
        let (u, prev) = apply_monitor_brightness_from_lux(300.0, &monitors, &settings, Some(&prev));
        all.extend(u);

        let (u, _) = apply_monitor_brightness_from_lux(300.0, &monitors, &settings, Some(&prev));
        all.extend(u);

        assert_eq!(
            all,
            vec![("B".into(), 50), ("B".into(), 75), ("B".into(), 75)]
        );
    }

    #[test]
    fn piecewise_linear_curve_and_clamping() {
        let curve = LuxCurve {
            points: vec![
                LuxCurvePoint {
                    lux: 0.0,
                    brightness: 10.0,
                },
                LuxCurvePoint {
                    lux: 100.0,
                    brightness: 50.0,
                },
                LuxCurvePoint {
                    lux: 500.0,
                    brightness: 90.0,
                },
            ],
        };
        assert_eq!(curve.evaluate(0.0, 15, 85), 15);
        assert_eq!(curve.evaluate(50.0, 15, 85), 30);
        assert_eq!(curve.evaluate(300.0, 15, 85), 70);
        assert_eq!(curve.evaluate(1000.0, 15, 85), 85);
    }

    #[test]
    fn hysteresis_deadband_suppresses_small_jitter() {
        let mut settings = BTreeMap::new();
        settings.insert(
            "m1".into(),
            MonitorSensorSettings {
                enabled: true,
                min_lux: 0.0,
                max_lux: 100.0,
                hysteresis_percent: 5,
                ..Default::default()
            },
        );
        let mut monitors = BTreeMap::new();
        monitors.insert("m1".into(), "A".into());

        let (u1, prev) = apply_monitor_brightness_from_lux(50.0, &monitors, &settings, None);
        assert_eq!(u1, vec![("A".into(), 50)]);

        // Change of +3% is within 5% deadband
        let (u2, prev) = apply_monitor_brightness_from_lux(53.0, &monitors, &settings, Some(&prev));
        assert!(u2.is_empty());

        // Change of +5% triggers update
        let (u3, _) = apply_monitor_brightness_from_lux(55.0, &monitors, &settings, Some(&prev));
        assert_eq!(u3, vec![("A".into(), 55)]);
    }

    #[test]
    fn fake_sensor_controller_and_smoothing() {
        let mut config = LightSensorConfig {
            enabled: true,
            smoothing_window: 2,
            ..Default::default()
        };
        config.monitor_settings.insert(
            "primary".into(),
            MonitorSensorSettings {
                enabled: true,
                min_lux: 0.0,
                max_lux: 100.0,
                ..Default::default()
            },
        );
        let mut monitors = BTreeMap::new();
        monitors.insert("primary".into(), "MON1".into());

        let mut fake = FakeLightSensor::new(0.0);
        fake.push_sequence([20.0, 60.0]);

        let mut ctrl = LightSensorController::new(config);
        assert_eq!(
            ctrl.poll(&mut fake, &monitors).unwrap(),
            vec![("MON1".into(), 20)]
        );
        // Smoothed average of (20, 60) = 40
        assert_eq!(
            ctrl.poll(&mut fake, &monitors).unwrap(),
            vec![("MON1".into(), 40)]
        );
    }

    #[test]
    fn windows_sensor_fails_gracefully_without_hardware() {
        let mut sensor = WindowsAmbientLightSensor::new();
        match sensor.read_lux() {
            Ok(lux) => assert!(lux.is_finite() && lux >= 0.0),
            Err(
                SensorError::Unavailable
                | SensorError::PermissionDenied
                | SensorError::ReadFailed(_),
            ) => {}
            Err(other) => panic!("unexpected error variant: {other:?}"),
        }
    }

    #[test]
    fn lux_bounds_linear_mapping_and_clamping() {
        // Linear ramp from 100..500 lux, clamped to 20..80%
        assert_eq!(
            get_brightness_from_lux_bounds(0.0, 100.0, 500.0, 20, 80),
            20
        );
        assert_eq!(
            get_brightness_from_lux_bounds(100.0, 100.0, 500.0, 20, 80),
            20
        );
        assert_eq!(
            get_brightness_from_lux_bounds(300.0, 100.0, 500.0, 20, 80),
            50
        );
        assert_eq!(
            get_brightness_from_lux_bounds(460.0, 100.0, 500.0, 20, 80),
            80
        );
        assert_eq!(
            get_brightness_from_lux_bounds(900.0, 100.0, 500.0, 20, 80),
            80
        );
    }

    #[test]
    fn lux_bounds_handles_equal_inverted_and_non_finite() {
        // Equal or inverted bounds safely clamp to min_brightness without dividing by zero
        assert_eq!(
            get_brightness_from_lux_bounds(250.0, 500.0, 500.0, 15, 90),
            15
        );
        assert_eq!(
            get_brightness_from_lux_bounds(250.0, 600.0, 200.0, 15, 90),
            15
        );
        // Non-finite lux or bounds return clamped min_brightness
        assert_eq!(
            get_brightness_from_lux_bounds(f64::NAN, 0.0, 1000.0, 12, 95),
            12
        );
        assert_eq!(
            get_brightness_from_lux_bounds(f64::INFINITY, 0.0, 1000.0, 12, 95),
            12
        );
        assert_eq!(
            get_brightness_from_lux_bounds(100.0, f64::NAN, 1000.0, 12, 95),
            12
        );
    }

    #[test]
    fn lux_preview_points_match_bounded_ramp() {
        let pts = build_lux_preview_points(100.0, 500.0, 20, 80);
        // Ramp starts at 100 + 0.2 * 400 = 180 lux (20%), ends at 100 + 0.8 * 400 = 420 lux (80%)
        assert_eq!(pts, vec![(0.0, 20), (180.0, 20), (420.0, 80), (500.0, 80)]);

        // Equal bounds produce a flat preview line at min_brightness
        let flat = build_lux_preview_points(300.0, 300.0, 25, 90);
        assert_eq!(flat, vec![(0.0, 25), (300.0, 25)]);

        // Full 0..1000 lux, 0..100% produces clean 2-point diagonal
        let diag = build_lux_preview_points(0.0, 1000.0, 0, 100);
        assert_eq!(diag, vec![(0.0, 0), (1000.0, 100)]);
    }

    #[test]
    fn light_sensor_worker_deduplicates_in_flight_polls_and_shuts_down_cleanly() {
        use std::sync::atomic::AtomicUsize;
        use std::time::{Duration, Instant};

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_worker = calls.clone();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (notified_tx, notified_rx) = mpsc::channel::<()>();

        let mut worker = LightSensorWorker::start_with_reader(
            Box::new(move |kind| {
                let n = calls_worker.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    let _ = started_tx.send(());
                    let _ = release_rx.recv_timeout(Duration::from_secs(2));
                }
                match kind {
                    SensorKind::Fake => Ok(250.0 + n as f64),
                    SensorKind::Windows | SensorKind::Yocto => Ok(100.0 + n as f64),
                }
            }),
            Some(Box::new(move || {
                let _ = notified_tx.send(());
            })),
        );

        let t0 = Instant::now();
        assert!(worker.request_poll(SensorKind::Windows));
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("first poll should start on worker thread");

        // While first poll is blocked, additional requests are deduplicated immediately.
        assert!(!worker.request_poll(SensorKind::Windows));
        assert!(!worker.request_poll(SensorKind::Fake));
        assert!(t0.elapsed() < Duration::from_millis(200));

        // Unblock the first poll and verify reading arrives.
        let _ = release_tx.send(());
        notified_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("notify callback should fire");
        assert_eq!(worker.try_recv(), Some(Ok(100.0)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Once completed, a new poll is accepted.
        assert!(worker.request_poll(SensorKind::Fake));
        notified_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("second notify callback should fire");
        assert_eq!(worker.try_recv(), Some(Ok(251.0)));
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        worker.shutdown();
        assert!(!worker.request_poll(SensorKind::Fake));
    }

    #[test]
    fn light_sensor_worker_preserves_sensor_errors() {
        use std::time::Duration;

        let (notified_tx, notified_rx) = mpsc::channel::<()>();
        let mut worker = LightSensorWorker::start_with_reader(
            Box::new(|kind| match kind {
                SensorKind::Windows => Err(SensorError::PermissionDenied),
                SensorKind::Fake => Err(SensorError::InvalidReading(-5.0)),
                SensorKind::Yocto => Err(SensorError::Unavailable),
            }),
            Some(Box::new(move || {
                let _ = notified_tx.send(());
            })),
        );

        assert!(worker.request_poll(SensorKind::Windows));
        notified_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("notify callback should fire on error");
        assert_eq!(worker.try_recv(), Some(Err(SensorError::PermissionDenied)));

        assert!(worker.request_poll(SensorKind::Fake));
        notified_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("notify callback should fire on invalid reading");
        assert_eq!(
            worker.try_recv(),
            Some(Err(SensorError::InvalidReading(-5.0)))
        );

        worker.shutdown();
    }

    #[test]
    fn evaluate_and_preview_light_sensor_curve_respects_points_and_clamps() {
        let curve = vec![
            (0.0, 10),
            (50.0, 35),
            (200.0, 65),
            (500.0, 85),
            (1000.0, 100),
        ];
        // Midpoint between (50, 35) and (200, 65) at 125 lux => 50%
        assert_eq!(
            evaluate_light_sensor_curve(125.0, &curve, 0.0, 1000.0, 10, 100),
            50
        );
        // Clamped to [20, 80]
        assert_eq!(
            evaluate_light_sensor_curve(0.0, &curve, 0.0, 1000.0, 20, 80),
            20
        );
        assert_eq!(
            evaluate_light_sensor_curve(1000.0, &curve, 0.0, 1000.0, 20, 80),
            80
        );

        let preview = build_curve_preview_points(&curve, 0.0, 1000.0, 20, 80);
        assert_eq!(
            preview,
            vec![
                (0.0, 20),
                (50.0, 35),
                (200.0, 65),
                (500.0, 80),
                (1000.0, 80)
            ]
        );

        // Empty curve falls back to linear bounds
        assert_eq!(
            evaluate_light_sensor_curve(500.0, &[], 0.0, 1000.0, 10, 100),
            50
        );
        assert_eq!(
            build_curve_preview_points(&[], 0.0, 1000.0, 0, 100),
            vec![(0.0, 0), (1000.0, 100)]
        );
    }
}
