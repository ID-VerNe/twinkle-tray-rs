//! Ambient light sensor framework, lux-to-brightness curves, smoothing,
//! deterministic [`FakeLightSensor`], and Windows COM [`WindowsAmbientLightSensor`].
//!
//! Parity targets:
//! - `src/light-sensor/light-sensor.utilts.js`
//! - `src/light-sensor/light-sensor.js`
//! - `src/light-sensor/sensors/windows-ambient-light-sensor.js`
//! - `src/light-sensor/sensors/fake-light-sensor.js`
//! - `tests/light-sensor.test.cjs`

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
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
        if let Some(last) = pts.last_mut()
            && (last.0 - x).abs() <= f64::EPSILON
        {
            last.1 = y;
            return;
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

/// Rescale valid sorted `curve` points from their source lux span `[src_min, src_max]`
/// onto `[min_lux, max_lux]`.
///
/// Returns `None` when fewer than 2 valid points exist, `src_max <= src_min`, or bounds
/// are invalid (`!min_lux.is_finite() || !max_lux.is_finite() || max_lux <= min_lux`).
fn rescale_curve_points(
    curve: &[(f64, u8)],
    min_lux: f64,
    max_lux: f64,
) -> Option<Vec<LuxCurvePoint>> {
    if !min_lux.is_finite() || !max_lux.is_finite() || max_lux <= min_lux {
        return None;
    }
    let mut valid: Vec<(f64, u8)> = curve
        .iter()
        .filter(|(l, _)| l.is_finite() && *l >= 0.0)
        .copied()
        .collect();
    if valid.len() < 2 {
        return None;
    }
    valid.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let src_min = valid.first()?.0;
    let src_max = valid.last()?.0;
    let src_span = src_max - src_min;
    if src_span <= 0.0 || !src_span.is_finite() {
        return None;
    }
    let dst_span = max_lux - min_lux;
    Some(
        valid
            .into_iter()
            .map(|(l, b)| {
                let scaled_lux = min_lux + ((l - src_min) / src_span) * dst_span;
                LuxCurvePoint {
                    lux: scaled_lux,
                    brightness: b.min(100) as f64,
                }
            })
            .collect(),
    )
}

/// Evaluate ambient `lux` using a persisted `(lux, brightness)` curve rescaled onto
/// `[min_lux, max_lux]` and clamped to `[min_brightness, max_brightness]`.
///
/// Falls back to [`get_brightness_from_lux_bounds`] when `curve` has fewer than 2 valid points
/// or a collapsed lux domain, and returns clamped `min_brightness` when `min_lux >= max_lux`
/// or any bound is non-finite.
pub fn evaluate_light_sensor_curve(
    lux: f64,
    curve: &[(f64, u8)],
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
    if let Some(points) = rescale_curve_points(curve, min_lux, max_lux) {
        get_brightness_from_curve(lux, &points, lo, hi)
    } else {
        get_brightness_from_lux_bounds(lux, min_lux, max_lux, lo, hi)
    }
}

/// Build sorted, brightness-clamped `(lux, brightness)` preview points for the sparkline from
/// the active `curve` rescaled onto `[min_lux, max_lux]`. Includes a leading `(0.0, first)`
/// segment when `min_lux > 0.0`, and falls back to [`build_lux_preview_points`] when `curve`
/// has fewer than 2 valid points, a collapsed domain, or invalid bounds.
pub fn build_curve_preview_points(
    curve: &[(f64, u8)],
    min_lux: f64,
    max_lux: f64,
    min_brightness: u8,
    max_brightness: u8,
) -> Vec<(f64, u8)> {
    let lo = min_brightness.min(100);
    let hi = max_brightness.min(100).max(lo);
    if !min_lux.is_finite() || !max_lux.is_finite() || max_lux <= min_lux {
        return build_lux_preview_points(min_lux, max_lux, lo, hi);
    }
    let Some(rescaled) = rescale_curve_points(curve, min_lux, max_lux) else {
        return build_lux_preview_points(min_lux, max_lux, lo, hi);
    };
    let mut pts: Vec<(f64, u8)> = Vec::with_capacity(rescaled.len() + 1);
    if min_lux > 0.0
        && let Some(first) = rescaled.first()
    {
        let first_b = (first.brightness.round() as u8).clamp(lo, hi);
        pts.push((0.0, first_b));
    }
    for p in rescaled {
        let b = (p.brightness.round() as u8).clamp(lo, hi);
        pts.push((p.lux, b));
    }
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
    if let Some(last) = sorted.last()
        && lux >= last.lux
    {
        return last.brightness.clamp(lo, hi).round() as u8;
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
}

impl FakeLightSensor {
    pub fn new(initial_lux: f64) -> Self {
        Self {
            available: true,
            current_lux: initial_lux,
        }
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
        let val = self.current_lux;
        if !val.is_finite() || val < 0.0 {
            return Err(SensorError::InvalidReading(val));
        }
        Ok(val)
    }
}

/// Real Windows Ambient Light Sensor backend using `ISensorManager` COM APIs.
///
/// Gracefully returns [`SensorError::Unavailable`] on desktops without hardware sensors.
#[cfg(windows)]
pub struct WindowsAmbientLightSensor {
    last_count: usize,
    manager: Option<windows::Win32::Devices::Sensors::ISensorManager>,
    sensor: Option<windows::Win32::Devices::Sensors::ISensor>,
}

#[cfg(windows)]
impl WindowsAmbientLightSensor {
    pub fn new() -> Self {
        Self {
            last_count: 0,
            manager: None,
            sensor: None,
        }
    }

    fn map_access_or(err: windows::core::Error, fallback: SensorError) -> SensorError {
        use windows::Win32::Foundation::E_ACCESSDENIED;
        if err.code() == E_ACCESSDENIED {
            SensorError::PermissionDenied
        } else {
            fallback
        }
    }

    unsafe fn read_lux_from_sensor(
        sensor: &windows::Win32::Devices::Sensors::ISensor,
    ) -> Result<f64, SensorError> {
        use windows::Win32::Devices::Sensors::SENSOR_DATA_TYPE_LIGHT_LEVEL_LUX;
        use windows::Win32::System::Variant::{VT_I4, VT_R4, VT_R8, VT_UI4};

        let report = unsafe { sensor.GetData() }.map_err(|e| {
            let msg = format!("GetData: {e}");
            Self::map_access_or(e, SensorError::ReadFailed(msg))
        })?;

        let value =
            unsafe { report.GetSensorValue(&SENSOR_DATA_TYPE_LIGHT_LEVEL_LUX) }.map_err(|e| {
                let msg = format!("GetSensorValue: {e}");
                Self::map_access_or(e, SensorError::ReadFailed(msg))
            })?;

        let raw = unsafe { &value.as_raw().Anonymous.Anonymous };
        let lux = match raw.vt {
            x if x == VT_R4.0 => unsafe { raw.Anonymous.fltVal as f64 },
            x if x == VT_R8.0 => unsafe { raw.Anonymous.dblVal },
            x if x == VT_UI4.0 => unsafe { raw.Anonymous.ulVal as f64 },
            x if x == VT_I4.0 => unsafe { raw.Anonymous.lVal as f64 },
            other => {
                return Err(SensorError::ReadFailed(format!(
                    "unsupported PROPVARIANT vt={other}"
                )));
            }
        };

        if !lux.is_finite() || lux < 0.0 {
            return Err(SensorError::InvalidReading(lux));
        }

        Ok(lux)
    }

    fn ensure_sensor_in_mta(&mut self) -> Result<(), SensorError> {
        use windows::Win32::Devices::Sensors::{
            ISensorManager, SensorManager, SENSOR_TYPE_AMBIENT_LIGHT,
        };
        use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

        if self.sensor.is_some() {
            return Ok(());
        }

        unsafe {
            if self.manager.is_none() {
                let manager: ISensorManager =
                    CoCreateInstance(&SensorManager, None, CLSCTX_INPROC_SERVER)
                        .map_err(|e| Self::map_access_or(e, SensorError::Unavailable))?;
                self.manager = Some(manager);
            }

            let collection = match self
                .manager
                .as_ref()
                .expect("manager initialized")
                .GetSensorsByType(&SENSOR_TYPE_AMBIENT_LIGHT)
            {
                Ok(c) => c,
                Err(e) => {
                    self.manager = None;
                    return Err(Self::map_access_or(e, SensorError::Unavailable));
                }
            };

            let count = collection
                .GetCount()
                .map_err(|e| Self::map_access_or(e, SensorError::Unavailable))?;
            if count == 0 {
                self.last_count = 0;
                return Err(SensorError::Unavailable);
            }

            let sensor = collection.GetAt(0).map_err(|e| {
                let msg = format!("GetAt(0): {e}");
                Self::map_access_or(e, SensorError::ReadFailed(msg))
            })?;

            self.last_count = count as usize;
            self.sensor = Some(sensor);
            Ok(())
        }
    }

    /// Reads lux assuming COM is already initialized on the calling thread
    /// (e.g. a dedicated MTA worker thread initialized once with `COINIT_MULTITHREADED`).
    /// Reuses cached `ISensorManager` and `ISensor` handles across reads and retries
    /// acquisition once on error.
    pub fn read_lux_in_mta(&mut self) -> Result<f64, SensorError> {
        let had_cached_sensor = self.sensor.is_some();
        if let Err(err) = self.ensure_sensor_in_mta() {
            self.last_count = 0;
            return Err(err);
        }

        let first_attempt = {
            let sensor = self.sensor.as_ref().expect("sensor initialized");
            unsafe { Self::read_lux_from_sensor(sensor) }
        };

        match first_attempt {
            Ok(lux) => Ok(lux),
            Err(err) => {
                self.sensor = None;
                if !had_cached_sensor {
                    self.last_count = 0;
                    return Err(err);
                }
                // Cached handle failed: clear and attempt one immediate re-acquisition.
                self.manager = None;
                if let Err(reacq_err) = self.ensure_sensor_in_mta() {
                    self.last_count = 0;
                    return Err(reacq_err);
                }
                let sensor = self.sensor.as_ref().expect("sensor re-initialized");
                match unsafe { Self::read_lux_from_sensor(sensor) } {
                    Ok(lux) => Ok(lux),
                    Err(retry_err) => {
                        self.sensor = None;
                        self.last_count = 0;
                        Err(retry_err)
                    }
                }
            }
        }
    }

    fn read_windows_lux_initialized() -> Result<(f64, usize), SensorError> {
        use windows::Win32::Devices::Sensors::{
            ISensorManager, SensorManager, SENSOR_TYPE_AMBIENT_LIGHT,
        };
        use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

        unsafe {
            let manager: ISensorManager =
                CoCreateInstance(&SensorManager, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| Self::map_access_or(e, SensorError::Unavailable))?;

            let collection = manager
                .GetSensorsByType(&SENSOR_TYPE_AMBIENT_LIGHT)
                .map_err(|e| Self::map_access_or(e, SensorError::Unavailable))?;

            let count = collection
                .GetCount()
                .map_err(|e| Self::map_access_or(e, SensorError::Unavailable))?;
            if count == 0 {
                return Err(SensorError::Unavailable);
            }

            let sensor = collection.GetAt(0).map_err(|e| {
                let msg = format!("GetAt(0): {e}");
                Self::map_access_or(e, SensorError::ReadFailed(msg))
            })?;

            let lux = Self::read_lux_from_sensor(&sensor)?;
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
        Self::start_with_reader_factory(
            || {
                let mut win_sensor = WindowsAmbientLightSensor::new();
                let mut fake_sensor = FakeLightSensor::new(220.0);
                move |kind| match kind {
                    SensorKind::Fake => fake_sensor.read_lux(),
                    SensorKind::Windows | SensorKind::Yocto => win_sensor.read_lux_in_mta(),
                }
            },
            on_reading,
        )
    }

    /// Starts the background polling thread with a custom reader closure (used in tests).
    pub fn start_with_reader(
        reader: Box<dyn FnMut(SensorKind) -> Result<f64, SensorError> + Send + 'static>,
        on_reading: Option<Box<dyn Fn() + Send + 'static>>,
    ) -> Self {
        Self::start_with_reader_factory(move || reader, on_reading)
    }

    fn start_with_reader_factory<F, R>(
        make_reader: F,
        on_reading: Option<Box<dyn Fn() + Send + 'static>>,
    ) -> Self
    where
        F: FnOnce() -> R + Send + 'static,
        R: FnMut(SensorKind) -> Result<f64, SensorError>,
    {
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

                {
                    // Construct and drop `reader` (and any cached COM interfaces it owns)
                    // strictly inside this inner scope before `CoUninitialize()` runs.
                    let mut reader = make_reader();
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
                    drop(reader);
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
        match lock.lock() {
            Ok(mut state) => {
                if state.shutdown {
                    self.in_flight.store(false, Ordering::Release);
                    return false;
                }
                state.pending_kind = Some(kind);
                cv.notify_one();
                true
            }
            Err(_) => {
                self.in_flight.store(false, Ordering::Release);
                false
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lux_smoother_sliding_window_filtering_and_reset() {
        let mut smoother = LuxSmoother::new(2);
        assert_eq!(smoother.average(), 0.0);
        assert_eq!(smoother.push(-5.0), None);
        assert_eq!(smoother.push(f64::NAN), None);
        assert_eq!(smoother.push(f64::INFINITY), None);
        assert_eq!(smoother.push(20.0), Some(20.0));
        assert_eq!(smoother.push(60.0), Some(40.0));
        // Oldest sample (20.0) is evicted when window capacity (2) is exceeded.
        assert_eq!(smoother.push(100.0), Some(80.0));
        smoother.reset();
        assert_eq!(smoother.average(), 0.0);
        assert_eq!(smoother.push(10.0), Some(10.0));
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

    #[test]
    fn curve_domain_rescales_to_min_and_max_lux_and_aligns_preview() {
        let curve = vec![
            (0.0, 10),
            (50.0, 35),
            (200.0, 65),
            (500.0, 85),
            (1000.0, 100),
        ];

        // Raising max_lux to 2000.0 stretches endpoints to 0.0..=2000.0
        assert_eq!(
            evaluate_light_sensor_curve(0.0, &curve, 0.0, 2000.0, 10, 100),
            10
        );
        assert_eq!(
            evaluate_light_sensor_curve(100.0, &curve, 0.0, 2000.0, 10, 100),
            35
        );
        assert_eq!(
            evaluate_light_sensor_curve(1000.0, &curve, 0.0, 2000.0, 10, 100),
            85
        );
        assert_eq!(
            evaluate_light_sensor_curve(2000.0, &curve, 0.0, 2000.0, 10, 100),
            100
        );
        assert_eq!(
            build_curve_preview_points(&curve, 0.0, 2000.0, 10, 100),
            vec![
                (0.0, 10),
                (100.0, 35),
                (400.0, 65),
                (1000.0, 85),
                (2000.0, 100),
            ]
        );

        // Raising min_lux to 100.0 with max_lux = 500.0 maps <= 100.0 to clamped min_brightness
        // and includes a leading (0.0, 15) flat segment in preview points.
        assert_eq!(
            evaluate_light_sensor_curve(0.0, &curve, 100.0, 500.0, 15, 95),
            15
        );
        assert_eq!(
            evaluate_light_sensor_curve(100.0, &curve, 100.0, 500.0, 15, 95),
            15
        );
        // 500 / 1000 = 0.5 -> 100 + 0.5 * 400 = 300 lux => 85%
        assert_eq!(
            evaluate_light_sensor_curve(300.0, &curve, 100.0, 500.0, 15, 95),
            85
        );
        assert_eq!(
            evaluate_light_sensor_curve(500.0, &curve, 100.0, 500.0, 15, 95),
            95
        );
        let preview = build_curve_preview_points(&curve, 100.0, 500.0, 15, 95);
        assert_eq!(preview[0], (0.0, 15));
        assert_eq!(preview[1], (100.0, 15));
        assert_eq!(preview.last(), Some(&(500.0, 95)));
        for &(lux, pct) in &preview {
            assert_eq!(
                evaluate_light_sensor_curve(lux, &curve, 100.0, 500.0, 15, 95),
                pct
            );
        }

        // Degenerate or non-finite bounds safely return clamped min_brightness without NaN/panic
        assert_eq!(
            evaluate_light_sensor_curve(250.0, &curve, 500.0, 500.0, 18, 90),
            18
        );
        assert_eq!(
            evaluate_light_sensor_curve(250.0, &curve, f64::NAN, 500.0, 18, 90),
            18
        );
        assert_eq!(
            build_curve_preview_points(&curve, 500.0, 500.0, 18, 90),
            vec![(0.0, 18), (500.0, 18)]
        );

        // Collapsed source curve domain falls back to linear bounds
        let collapsed = vec![(100.0, 20), (100.0, 80)];
        assert_eq!(
            evaluate_light_sensor_curve(300.0, &collapsed, 100.0, 500.0, 20, 80),
            50
        );
        assert_eq!(
            build_curve_preview_points(&collapsed, 100.0, 500.0, 20, 80),
            build_lux_preview_points(100.0, 500.0, 20, 80)
        );
    }

    #[test]
    fn light_sensor_worker_drops_reader_before_shutdown_completes() {
        let dropped = Arc::new(AtomicBool::new(false));
        let dropped_guard = Arc::clone(&dropped);

        struct DropTracker(Arc<AtomicBool>);
        impl Drop for DropTracker {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let tracker = DropTracker(dropped_guard);
        let mut worker = LightSensorWorker::start_with_reader(
            Box::new(move |_kind| {
                let _ = &tracker;
                Ok(123.0)
            }),
            None,
        );
        assert!(!dropped.load(Ordering::SeqCst));
        worker.shutdown();
        assert!(dropped.load(Ordering::SeqCst));
    }
}
