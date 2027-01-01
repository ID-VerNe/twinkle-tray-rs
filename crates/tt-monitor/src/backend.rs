use std::collections::{BTreeMap, BTreeSet, HashMap};
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use tt_core::{
    clamp_percent, clamp_software_brightness, get_volume_maximum, percent_to_raw,
    percent_to_sdr_nits, raw_to_percent_range, scale_volume, InputSource, MonitorInfo,
    WorkerConfig,
};

/// Error returned by a monitor backend operation.
#[derive(Debug, Clone)]
pub struct BackendError {
    pub code: &'static str,
    pub message: String,
    pub transient: bool,
}

impl BackendError {
    pub fn not_found(id: &str) -> Self {
        Self {
            code: "not_found",
            message: format!("monitor not found: {id}"),
            transient: false,
        }
    }

    pub fn unsupported(msg: impl Into<String>) -> Self {
        Self {
            code: "unsupported",
            message: msg.into(),
            transient: false,
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn io(msg: impl Into<String>) -> Self {
        Self {
            code: "io_error",
            message: msg.into(),
            transient: false,
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn transient_io(msg: impl Into<String>) -> Self {
        Self {
            code: "io_error",
            message: msg.into(),
            transient: true,
        }
    }
}

/// Abstract monitor control backend implemented by real Windows APIs and mock mode.
///
/// Uses `&self` with interior synchronization so per-monitor worker threads and the
/// enumeration thread can execute concurrently without holding a global lock across I/O.
pub trait MonitorBackend: Send + Sync {
    /// Applies a stateful worker configuration snapshot synchronized from `tt-app`.
    fn apply_config(&self, _config: WorkerConfig) {}

    /// Marks `monitor_id` as quarantined so DDC/CI probes and writes are skipped.
    fn quarantine_monitor(&self, _monitor_id: &str) {}

    /// Removes `monitor_id` from crash quarantine. Returns `true` if it was quarantined.
    fn clear_quarantine(&self, _monitor_id: &str) -> bool {
        false
    }

    /// Returns `true` if `id` or `key` is currently quarantined.
    fn is_quarantined(&self, _id: &str, _key: &str) -> bool {
        false
    }

    /// Records candidate monitor IDs that were concurrently active during a prior crash so
    /// the startup enumeration pass probes them sequentially to isolate any repeat crash.
    fn set_sequential_probe_candidates(&self, _monitor_ids: BTreeSet<String>) {}

    /// Enumerates all active monitors. When `include_capabilities` is true, probes contrast/VCP/inputs.
    fn enumerate(&self, include_capabilities: bool) -> Vec<MonitorInfo>;

    /// Performs a full refresh that re-reads live hardware control values for supported
    /// controls without unnecessarily re-reading slow capabilities strings.
    fn refresh_all(&self) -> Vec<MonitorInfo> {
        self.enumerate(true)
    }

    /// Sets brightness percentage (`0..=100`) for `id`, returning `(clamped_percent, raw_value)`.
    fn set_brightness(&self, id: &str, value: u8) -> Result<(u8, u32), BackendError>;

    /// Sets contrast percentage (`0..=100`) for `id`, returning `(clamped_percent, raw_value, contrast_max)`.
    fn set_contrast(&self, id: &str, value: u8) -> Result<(u8, u32, u32), BackendError>;

    /// Sets audio volume percentage (`0..=100`) via VCP `0x62`.
    fn set_volume(&self, id: &str, value: u8) -> Result<(u8, u32, u32), BackendError>;

    /// Sets audio mute state via VCP `0x8D`.
    fn set_mute(&self, id: &str, muted: bool) -> Result<u32, BackendError>;

    /// Sets active video input source via VCP `0x60`.
    fn set_input(&self, id: &str, code: u16) -> Result<u32, BackendError>;

    /// Sets monitor power mode via VCP `0xD6`.
    fn set_power(&self, id: &str, on: bool) -> Result<u32, BackendError>;

    /// Sets HDR SDR white level mapped from `0..=100%` to `80..=480` nits.
    fn set_sdr_white_level(&self, id: &str, percent: u8) -> Result<(u8, u32), BackendError>;

    /// Sets software gamma ramp brightness (`20..=100%`).
    fn set_gamma_brightness(&self, id: &str, percent: u8) -> Result<(u8, u32), BackendError>;

    /// Reads an arbitrary VCP feature code, returning `(current, max)`.
    fn get_vcp_feature(&self, id: &str, code: u8) -> Result<(u32, u32), BackendError>;

    /// Writes an arbitrary VCP feature code.
    fn set_vcp_feature(&self, id: &str, code: u8, value: u16) -> Result<(u32, u32), BackendError>;
}

/// Deterministic mock backend for testing UI/IPC without DDC/CI hardware.
pub struct MockBackend {
    monitors: RwLock<Vec<MonitorInfo>>,
    config: RwLock<WorkerConfig>,
    quarantined: RwLock<BTreeSet<String>>,
    sequential_probe_candidates: RwLock<BTreeSet<String>>,
    state_cache: MonitorStateCache,
    #[cfg(test)]
    discovery_count: AtomicUsize,
}

impl MockBackend {
    pub fn new() -> Self {
        Self::with_monitors_inner(MonitorInfo::mock_monitors())
    }

    #[cfg(test)]
    pub fn with_monitors(monitors: Vec<MonitorInfo>) -> Self {
        Self::with_monitors_inner(monitors)
    }

    fn with_monitors_inner(monitors: Vec<MonitorInfo>) -> Self {
        let state_cache = MonitorStateCache::new();
        for m in &monitors {
            state_cache.upsert(
                m.id.clone(),
                StaticCapabilities {
                    supports_contrast: m.supports_contrast,
                    contrast_min: 0,
                    contrast_max: 100,
                    supports_volume: m.supports_volume,
                    volume_max: m.volume_max,
                    supports_mute: m.supports_mute,
                    supports_power: m.supports_power,
                    supports_input: m.supports_input,
                    inputs: m.inputs.clone(),
                    discovery_complete: true,
                },
                LiveControlState {
                    contrast: m.contrast,
                    volume: m.volume,
                    muted: m.muted,
                    power_on: m.power_on,
                    current_input: m.current_input,
                    features: m.features.clone(),
                },
            );
        }
        Self {
            monitors: RwLock::new(monitors),
            config: RwLock::new(WorkerConfig::default()),
            quarantined: RwLock::new(BTreeSet::new()),
            sequential_probe_candidates: RwLock::new(BTreeSet::new()),
            state_cache,
            #[cfg(test)]
            discovery_count: AtomicUsize::new(0),
        }
    }

    #[cfg(test)]
    pub fn cached_monitor_count(&self) -> usize {
        self.state_cache.len()
    }

    #[cfg(test)]
    pub fn discovery_count(&self) -> usize {
        self.discovery_count.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub fn remove_monitor(&self, id: &str) {
        self.monitors
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|m| m.id != id && m.key != id);
    }

    #[cfg(test)]
    pub fn sequential_probe_candidates(&self) -> BTreeSet<String> {
        self.sequential_probe_candidates
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn is_ddc_blocked(&self, mon: &MonitorInfo) -> bool {
        if mon.is_internal {
            return false;
        }
        let cfg = self.config.read().unwrap_or_else(|p| p.into_inner());
        cfg.is_ddc_disabled(&mon.id, &mon.key) || self.is_quarantined(&mon.id, &mon.key)
    }

    fn find_mut<'a>(
        monitors: &'a mut [MonitorInfo],
        id: &str,
    ) -> Result<&'a mut MonitorInfo, BackendError> {
        monitors
            .iter_mut()
            .find(|m| m.id == id || m.key == id)
            .ok_or_else(|| BackendError::not_found(id))
    }
}

impl Default for MockBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MonitorBackend for MockBackend {
    fn apply_config(&self, config: WorkerConfig) {
        let prev = self
            .config
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if prev.disabled_ddc_displays != config.disabled_ddc_displays
            || prev.user_vcp_overrides != config.user_vcp_overrides
        {
            let monitors = self.monitors.read().unwrap_or_else(|p| p.into_inner());
            for m in monitors.iter() {
                if prev.is_ddc_disabled(&m.id, &m.key) != config.is_ddc_disabled(&m.id, &m.key)
                    || prev.vcp_override(&m.id, &m.key) != config.vcp_override(&m.id, &m.key)
                {
                    self.state_cache.invalidate(&m.id);
                }
            }
        }
        *self.config.write().unwrap_or_else(|p| p.into_inner()) = config;
    }

    fn quarantine_monitor(&self, monitor_id: &str) {
        self.quarantined
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(monitor_id.to_string());
        self.state_cache.invalidate(monitor_id);
    }

    fn clear_quarantine(&self, monitor_id: &str) -> bool {
        let removed = self
            .quarantined
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .remove(monitor_id);
        if removed {
            self.state_cache.invalidate(monitor_id);
        }
        removed
    }

    fn is_quarantined(&self, id: &str, key: &str) -> bool {
        let q = self.quarantined.read().unwrap_or_else(|p| p.into_inner());
        q.contains(id) || (!key.is_empty() && q.contains(key))
    }

    fn set_sequential_probe_candidates(&self, monitor_ids: BTreeSet<String>) {
        *self
            .sequential_probe_candidates
            .write()
            .unwrap_or_else(|p| p.into_inner()) = monitor_ids;
    }

    fn enumerate(&self, _include_capabilities: bool) -> Vec<MonitorInfo> {
        let cfg = self
            .config
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let monitors = self.monitors.read().unwrap_or_else(|p| p.into_inner());
        let mut out = Vec::with_capacity(monitors.len());
        let mut active_ids = BTreeSet::new();
        for m in monitors.iter() {
            if cfg.hide_closed_lid && cfg.lid_closed && m.is_internal {
                continue;
            }
            let mut info = m.clone();
            let is_quarantined = !info.is_internal && self.is_quarantined(&info.id, &info.key);
            info.ddc_quarantined = is_quarantined;
            if !info.is_internal && (cfg.is_ddc_disabled(&info.id, &info.key) || is_quarantined) {
                info.disabled = true;
            } else if let Some(override_code) = cfg.vcp_override(&info.id, &info.key) {
                info.brightness_vcp_code = Some(override_code);
            }
            active_ids.insert(info.id.clone());
            let (cached_static, _) = self.state_cache.snapshot(&info.id);
            let live_state = LiveControlState {
                contrast: info.contrast,
                volume: info.volume,
                muted: info.muted,
                power_on: info.power_on,
                current_input: info.current_input,
                features: info.features.clone(),
            };
            if cached_static.is_some() {
                self.state_cache.update_live(&info.id, |live| {
                    *live = live_state;
                });
            } else {
                #[cfg(test)]
                self.discovery_count.fetch_add(1, Ordering::SeqCst);
                self.state_cache.upsert(
                    info.id.clone(),
                    StaticCapabilities {
                        supports_contrast: info.supports_contrast,
                        contrast_min: 0,
                        contrast_max: 100,
                        supports_volume: info.supports_volume,
                        volume_max: info.volume_max,
                        supports_mute: info.supports_mute,
                        supports_power: info.supports_power,
                        supports_input: info.supports_input,
                        inputs: info.inputs.clone(),
                        discovery_complete: true,
                    },
                    live_state,
                );
            }
            out.push(info);
        }
        self.state_cache.prune_inactive(&active_ids);
        out
    }

    fn refresh_all(&self) -> Vec<MonitorInfo> {
        self.enumerate(true)
    }

    fn set_brightness(&self, id: &str, value: u8) -> Result<(u8, u32), BackendError> {
        let clamped = clamp_percent(i32::from(value));
        let cfg = self
            .config
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let mut monitors = self.monitors.write().unwrap_or_else(|p| p.into_inner());
        let mon = Self::find_mut(&mut monitors, id)?;
        if self.is_ddc_blocked(mon) {
            return Err(BackendError::unsupported(format!(
                "DDC/CI is disabled or quarantined for {}",
                mon.name
            )));
        }
        let raw = percent_to_raw(clamped, mon.brightness_min, mon.effective_max());
        mon.brightness = clamped;
        mon.brightness_raw = raw;
        let vcp_code = cfg
            .vcp_override(&mon.id, &mon.key)
            .or(mon.brightness_vcp_code);
        if let Some(code) = vcp_code {
            mon.brightness_vcp_code = Some(code);
            mon.features.insert(code, (raw, mon.effective_max()));
        }
        Ok((clamped, raw))
    }

    fn set_contrast(&self, id: &str, value: u8) -> Result<(u8, u32, u32), BackendError> {
        let clamped = clamp_percent(i32::from(value));
        let mut monitors = self.monitors.write().unwrap_or_else(|p| p.into_inner());
        let mon = Self::find_mut(&mut monitors, id)?;
        if self.is_ddc_blocked(mon) {
            return Err(BackendError::unsupported(format!(
                "DDC/CI is disabled or quarantined for {}",
                mon.name
            )));
        }
        if !mon.supports_contrast {
            return Err(BackendError::unsupported(format!(
                "monitor {} does not support contrast control",
                mon.name
            )));
        }
        let contrast_max = mon
            .features
            .get(&0x12)
            .map(|&(_, m)| m)
            .filter(|&m| m > 0)
            .unwrap_or(100);
        let raw = percent_to_raw(clamped, 0, contrast_max);
        mon.contrast = raw_to_percent_range(raw, 0, contrast_max);
        mon.features.insert(0x12, (raw, contrast_max));
        Ok((mon.contrast, raw, contrast_max))
    }

    fn set_volume(&self, id: &str, value: u8) -> Result<(u8, u32, u32), BackendError> {
        let clamped = clamp_percent(i32::from(value));
        let mut monitors = self.monitors.write().unwrap_or_else(|p| p.into_inner());
        let mon = Self::find_mut(&mut monitors, id)?;
        if self.is_ddc_blocked(mon) {
            return Err(BackendError::unsupported(format!(
                "DDC/CI is disabled or quarantined for {}",
                mon.name
            )));
        }
        if !mon.supports_volume {
            return Err(BackendError::unsupported(format!(
                "monitor {} does not support volume control",
                mon.name
            )));
        }
        let vol_max = get_volume_maximum(u32::from(mon.volume), mon.volume_max, None);
        let raw = scale_volume(
            f64::from(clamped),
            u32::from(mon.volume),
            vol_max,
            None,
            0.0,
            100.0,
        );
        mon.volume = clamped;
        mon.volume_max = vol_max;
        mon.features.insert(0x62, (raw, vol_max));
        Ok((clamped, raw, vol_max))
    }

    fn set_mute(&self, id: &str, muted: bool) -> Result<u32, BackendError> {
        let mut monitors = self.monitors.write().unwrap_or_else(|p| p.into_inner());
        let mon = Self::find_mut(&mut monitors, id)?;
        if self.is_ddc_blocked(mon) {
            return Err(BackendError::unsupported(format!(
                "DDC/CI is disabled or quarantined for {}",
                mon.name
            )));
        }
        if !mon.supports_mute {
            return Err(BackendError::unsupported(format!(
                "monitor {} does not support mute control",
                mon.name
            )));
        }
        mon.muted = muted;
        let raw = if muted { 1 } else { 2 };
        mon.features.insert(0x8D, (raw, 2));
        Ok(raw)
    }

    fn set_input(&self, id: &str, code: u16) -> Result<u32, BackendError> {
        let mut monitors = self.monitors.write().unwrap_or_else(|p| p.into_inner());
        let mon = Self::find_mut(&mut monitors, id)?;
        if self.is_ddc_blocked(mon) {
            return Err(BackendError::unsupported(format!(
                "DDC/CI is disabled or quarantined for {}",
                mon.name
            )));
        }
        if !mon.supports_input {
            return Err(BackendError::unsupported(format!(
                "monitor {} does not support input switching",
                mon.name
            )));
        }
        mon.current_input = Some(code);
        mon.features.insert(0x60, (u32::from(code), 0xFF));
        Ok(u32::from(code))
    }

    fn set_power(&self, id: &str, on: bool) -> Result<u32, BackendError> {
        let power_off_val = self
            .config
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .effective_power_off_value();
        let mut monitors = self.monitors.write().unwrap_or_else(|p| p.into_inner());
        let mon = Self::find_mut(&mut monitors, id)?;
        if self.is_ddc_blocked(mon) {
            return Err(BackendError::unsupported(format!(
                "DDC/CI is disabled or quarantined for {}",
                mon.name
            )));
        }
        if !mon.supports_power {
            return Err(BackendError::unsupported(format!(
                "monitor {} does not support power control",
                mon.name
            )));
        }
        mon.power_on = on;
        let raw = if on { 1 } else { power_off_val };
        mon.features.insert(0xD6, (raw, 5));
        Ok(raw)
    }

    fn set_sdr_white_level(&self, id: &str, percent: u8) -> Result<(u8, u32), BackendError> {
        let clamped = clamp_percent(i32::from(percent));
        let nits = percent_to_sdr_nits(clamped);
        let mut monitors = self.monitors.write().unwrap_or_else(|p| p.into_inner());
        let mon = Self::find_mut(&mut monitors, id)?;
        mon.sdr_white_level_nits = Some(nits);
        Ok((clamped, nits.round() as u32))
    }

    fn set_gamma_brightness(&self, id: &str, percent: u8) -> Result<(u8, u32), BackendError> {
        let clamped = clamp_software_brightness(i32::from(percent));
        let mut monitors = self.monitors.write().unwrap_or_else(|p| p.into_inner());
        let mon = Self::find_mut(&mut monitors, id)?;
        mon.gamma_brightness = Some(clamped);
        Ok((clamped, u32::from(clamped)))
    }

    fn get_vcp_feature(&self, id: &str, code: u8) -> Result<(u32, u32), BackendError> {
        let monitors = self.monitors.read().unwrap_or_else(|p| p.into_inner());
        let mon = monitors
            .iter()
            .find(|m| m.id == id || m.key == id)
            .ok_or_else(|| BackendError::not_found(id))?;
        if self.is_ddc_blocked(mon) {
            return Err(BackendError::unsupported(format!(
                "DDC/CI is disabled or quarantined for {}",
                mon.name
            )));
        }
        let &(cur, max) = mon
            .features
            .get(&code)
            .ok_or_else(|| BackendError::unsupported(format!("VCP 0x{code:02X} not cached")))?;
        Ok((cur, max))
    }

    fn set_vcp_feature(&self, id: &str, code: u8, value: u16) -> Result<(u32, u32), BackendError> {
        let mut monitors = self.monitors.write().unwrap_or_else(|p| p.into_inner());
        let mon = Self::find_mut(&mut monitors, id)?;
        if self.is_ddc_blocked(mon) {
            return Err(BackendError::unsupported(format!(
                "DDC/CI is disabled or quarantined for {}",
                mon.name
            )));
        }
        let max = mon.features.get(&code).map(|&(_, m)| m).unwrap_or(100);
        let val = u32::from(value);
        mon.features.insert(code, (val, max));
        match code {
            0x10 | 0x13 | 0x6B => {
                mon.brightness = raw_to_percent_range(val, mon.brightness_min, max.max(1));
                mon.brightness_raw = val;
            }
            0x12 => {
                mon.contrast = raw_to_percent_range(val, 0, max.max(1));
            }
            0x62 => {
                mon.volume = raw_to_percent_range(val, 0, max.max(1));
            }
            0x8D => {
                mon.muted = val == 1;
            }
            0x60 => {
                mon.current_input = Some(value);
            }
            0xD6 => {
                mon.power_on = val == 1;
            }
            _ => {}
        }
        Ok((val, max))
    }
}

/// Cached brightness transport or negative DDC/CI probe outcome per monitor ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum BrightnessProbeState {
    /// High-level DXVA2 `GetMonitorBrightness` / `SetMonitorBrightness`.
    HighLevel,
    /// Low-level VCP feature code (e.g. `0x10`, `0x13`, `0x6B`, `0x12`).
    Vcp(u8),
    /// All DDC/CI brightness probes failed on a valid physical handle.
    Unsupported,
}

/// Static hardware capabilities discovered once per monitor ID.
/// Kept separate from mutable live control values so routine refreshes never revert user changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticCapabilities {
    pub supports_contrast: bool,
    pub contrast_min: u32,
    pub contrast_max: u32,
    pub supports_volume: bool,
    pub volume_max: u32,
    pub supports_mute: bool,
    pub supports_power: bool,
    pub supports_input: bool,
    pub inputs: Vec<InputSource>,
    /// `true` when capability discovery finished without transient DDC/CI errors.
    pub discovery_complete: bool,
}

impl Default for StaticCapabilities {
    fn default() -> Self {
        Self {
            supports_contrast: false,
            contrast_min: 0,
            contrast_max: 100,
            supports_volume: false,
            volume_max: 100,
            supports_mute: false,
            supports_power: false,
            supports_input: false,
            inputs: Vec::new(),
            discovery_complete: true,
        }
    }
}

/// Mutable live control values tracked per monitor ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveControlState {
    pub contrast: u8,
    pub volume: u8,
    pub muted: bool,
    pub power_on: bool,
    pub current_input: Option<u16>,
    pub features: BTreeMap<u8, (u32, u32)>,
}

impl Default for LiveControlState {
    fn default() -> Self {
        Self {
            contrast: 50,
            volume: 50,
            muted: false,
            power_on: true,
            current_input: None,
            features: BTreeMap::new(),
        }
    }
}

/// Thread-safe cache separating static monitor capabilities, mutable live control state,
/// and cached brightness transport / negative probe outcomes.
#[derive(Debug, Default)]
pub struct MonitorStateCache {
    static_caps: RwLock<HashMap<String, StaticCapabilities>>,
    live_state: RwLock<HashMap<String, LiveControlState>>,
    brightness_probe: RwLock<HashMap<String, BrightnessProbeState>>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl MonitorStateCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn brightness_probe(&self, id: &str) -> Option<BrightnessProbeState> {
        self.brightness_probe
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .copied()
    }

    pub fn set_brightness_probe(&self, id: String, state: BrightnessProbeState) {
        self.brightness_probe
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id, state);
    }

    pub fn snapshot(&self, id: &str) -> (Option<StaticCapabilities>, Option<LiveControlState>) {
        let caps = self
            .static_caps
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .cloned();
        let live = self
            .live_state
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .cloned();
        (caps, live)
    }

    pub fn upsert(&self, id: String, caps: StaticCapabilities, live: LiveControlState) {
        self.static_caps
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id.clone(), caps);
        self.live_state
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id, live);
    }

    pub fn update_live(&self, id: &str, f: impl FnOnce(&mut LiveControlState)) {
        let mut live = self.live_state.write().unwrap_or_else(|p| p.into_inner());
        let entry = live.entry(id.to_string()).or_default();
        f(entry);
    }

    pub fn update_volume_max(&self, id: &str, vol_max: u32) {
        if let Some(caps) = self
            .static_caps
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .get_mut(id)
        {
            caps.volume_max = vol_max;
        }
    }

    pub fn contrast_bounds(&self, id: &str) -> (u32, u32) {
        self.static_caps
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .filter(|c| c.contrast_max > c.contrast_min)
            .map(|c| (c.contrast_min, c.contrast_max))
            .unwrap_or((0, 100))
    }

    pub fn clear_static_caps(&self) {
        self.static_caps
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
    }

    pub fn invalidate(&self, id: &str) {
        self.static_caps
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id);
        self.live_state
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id);
        self.brightness_probe
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id);
    }

    #[cfg(test)]
    pub fn clear(&self) {
        self.static_caps
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        self.live_state
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        self.brightness_probe
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.static_caps
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .len()
    }

    pub fn prune_inactive(&self, active_ids: &BTreeSet<String>) {
        self.static_caps
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|id, _| active_ids.contains(id));
        self.live_state
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|id, _| active_ids.contains(id));
        self.brightness_probe
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|id, _| active_ids.contains(id));
    }
}

/// Per-monitor cached handle store supporting concurrent access across distinct monitors
/// without holding a global lock during I/O, plus single-retry eviction on I/O errors.
#[cfg_attr(not(windows), allow(dead_code))]
pub struct HandleCache<H> {
    slots: Mutex<HashMap<String, Arc<Mutex<Option<H>>>>>,
}

impl<H> Default for HandleCache<H> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
impl<H> HandleCache<H> {
    pub fn new() -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
        }
    }

    fn slot_for(&self, id: &str) -> Arc<Mutex<Option<H>>> {
        let mut map = self.slots.lock().unwrap_or_else(|p| p.into_inner());
        map.entry(id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(None)))
            .clone()
    }

    /// Runs `op` using the cached handle for `id`, calling `open` on a cache miss,
    /// once to recover from a non-transient stale-handle `io_error`, or up to 3 attempts
    /// with short backoff on transient DDC/CI `io_error`s (for both cached and fresh handles).
    pub fn with_handle<T, Open, Op>(&self, id: &str, open: Open, op: Op) -> Result<T, BackendError>
    where
        Open: FnMut() -> Result<H, BackendError>,
        Op: FnMut(&H) -> Result<T, BackendError>,
    {
        self.with_handle_backoff(id, std::time::Duration::from_millis(50), open, op)
    }

    /// Testable variant of [`Self::with_handle`] with a configurable transient-retry backoff.
    pub fn with_handle_backoff<T, Open, Op>(
        &self,
        id: &str,
        retry_delay: std::time::Duration,
        mut open: Open,
        mut op: Op,
    ) -> Result<T, BackendError>
    where
        Open: FnMut() -> Result<H, BackendError>,
        Op: FnMut(&H) -> Result<T, BackendError>,
    {
        const MAX_TRANSIENT_ATTEMPTS: usize = 3;

        let slot = self.slot_for(id);
        let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());

        let had_cached = guard.is_some();
        let mut attempt = 0usize;
        let mut retried_stale = false;

        loop {
            if guard.is_none() {
                let fresh = open()?;
                *guard = Some(fresh);
            }
            let res = op(guard.as_ref().expect("handle just populated"));
            match res {
                Ok(val) => return Ok(val),
                Err(err) if err.code == "io_error" && err.transient => {
                    *guard = None;
                    attempt += 1;
                    if attempt >= MAX_TRANSIENT_ATTEMPTS {
                        return Err(err);
                    }
                    if !retry_delay.is_zero() {
                        std::thread::sleep(retry_delay);
                    }
                }
                Err(err) if err.code == "io_error" => {
                    *guard = None;
                    if had_cached && !retried_stale && attempt == 0 {
                        // Stale cached handle (e.g. sleep/wake/hotplug): evict and retry once.
                        retried_stale = true;
                        attempt += 1;
                        continue;
                    }
                    return Err(err);
                }
                Err(err) => return Err(err),
            }
        }
    }

    /// Seeds or replaces the cached handle for `id` using only its per-monitor slot lock.
    /// Any previously cached handle is dropped outside both the outer map lock and slot lock.
    pub fn insert(&self, id: &str, handle: H) {
        let slot = self.slot_for(id);
        let prev = {
            let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
            guard.replace(handle)
        };
        drop(prev);
    }

    /// Evicts any cached handle for `id`, dropping the handle outside the outer map lock.
    pub fn remove(&self, id: &str) {
        let slot = {
            let mut map = self.slots.lock().unwrap_or_else(|p| p.into_inner());
            map.remove(id)
        };
        if let Some(slot) = slot {
            let prev = {
                let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
                guard.take()
            };
            drop(prev);
        }
    }

    /// Evicts all handles whose monitor IDs are not present in `active_ids`,
    /// dropping removed handles outside the outer map lock.
    pub fn prune_inactive(&self, active_ids: &BTreeSet<String>) {
        let removed_slots: Vec<Arc<Mutex<Option<H>>>> = {
            let mut map = self.slots.lock().unwrap_or_else(|p| p.into_inner());
            let inactive: Vec<String> = map
                .keys()
                .filter(|id| !active_ids.contains(*id))
                .cloned()
                .collect();
            inactive
                .into_iter()
                .filter_map(|id| map.remove(&id))
                .collect()
        };
        for slot in removed_slots {
            let prev = {
                let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
                guard.take()
            };
            drop(prev);
        }
    }

    /// Evicts all cached handles (called when display topology is re-enumerated).
    #[cfg(test)]
    pub fn clear(&self) {
        let removed_slots: Vec<Arc<Mutex<Option<H>>>> = {
            let mut map = self.slots.lock().unwrap_or_else(|p| p.into_inner());
            map.drain().map(|(_, slot)| slot).collect()
        };
        for slot in removed_slots {
            let prev = {
                let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
                guard.take()
            };
            drop(prev);
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.slots.lock().unwrap_or_else(|p| p.into_inner()).len()
    }
}

/// Parses a Windows monitor device path such as
/// `\\?\DISPLAY#DELA1C2#4&1a2b3c4d&0&UID12345#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}`
/// into `(id, key, hwid)`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn parse_device_path(
    device_path: &str,
    fallback_index: usize,
) -> (String, String, Vec<String>) {
    let trimmed = device_path
        .strip_prefix(r"\\?\")
        .or_else(|| device_path.strip_prefix(r"\\.\"))
        .unwrap_or(device_path);

    let parts: Vec<&str> = trimmed
        .split('#')
        .filter(|segment| !segment.is_empty() && !segment.starts_with('{'))
        .collect();

    if parts.len() >= 3 {
        let hwid = vec![
            parts[0].to_string(),
            parts[1].to_string(),
            parts[2].to_string(),
        ];
        let id = format!(r"{}\{}\{}", parts[0], parts[1], parts[2]);
        let key = format!("{}_{}", parts[1], parts[2]);
        (id, key, hwid)
    } else if !trimmed.is_empty() {
        let id = trimmed.to_string();
        let key = format!("DISP_{fallback_index}");
        let hwid = vec!["DISPLAY".to_string(), key.clone()];
        (id, key, hwid)
    } else {
        let id = format!(r"DISPLAY\UNKNOWN\{fallback_index}");
        let key = format!("UNKNOWN_{fallback_index}");
        let hwid = vec![
            "DISPLAY".to_string(),
            "UNKNOWN".to_string(),
            fallback_index.to_string(),
        ];
        (id, key, hwid)
    }
}

/// Maps standard MCCS VCP `0x60` input codes to human-readable labels,
/// matching Twinkle Tray's `tests/input-sources.test.cjs`.
pub fn input_code_label(code: u16) -> String {
    match code {
        0x01 => "VGA-1".to_string(),
        0x02 => "VGA-2".to_string(),
        0x03 => "DVI-1".to_string(),
        0x04 => "DVI-2".to_string(),
        0x05 => "Composite video 1".to_string(),
        0x06 => "Composite video 2".to_string(),
        0x07 => "S-Video-1".to_string(),
        0x08 => "S-Video-2".to_string(),
        0x09 => "Tuner-1".to_string(),
        0x0A => "Tuner-2".to_string(),
        0x0B => "Tuner-3".to_string(),
        0x0C => "Component video (YPrPb/YCrCb) 1".to_string(),
        0x0D => "Component video (YPrPb/YCrCb) 2".to_string(),
        0x0E => "Component video (YPrPb/YCrCb) 3".to_string(),
        0x0F => "DisplayPort-1".to_string(),
        0x10 => "DisplayPort-2".to_string(),
        0x11 => "HDMI-1".to_string(),
        0x12 => "HDMI-2".to_string(),
        0x1B => "USB-C".to_string(),
        _ => format!("Input 0x{code:02X}"),
    }
}

/// Returns a standard MCCS input list when a monitor omits `60(...)` from its
/// capabilities string but responds to VCP `0x60` (`VCP_INPUT_SOURCE`).
/// Includes `current` when non-zero and not already listed.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn fallback_input_sources(current: u16) -> Vec<InputSource> {
    const COMMON_INPUTS: [u16; 7] = [0x0F, 0x10, 0x11, 0x12, 0x1B, 0x03, 0x01];
    let mut inputs: Vec<InputSource> = COMMON_INPUTS
        .iter()
        .map(|&code| InputSource::new(code, input_code_label(code)))
        .collect();
    if current != 0 && !COMMON_INPUTS.contains(&current) {
        inputs.push(InputSource::new(current, input_code_label(current)));
    }
    inputs
}

/// Parsed representation of a DDC/CI capabilities string's `vcp(...)` block.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedCapabilities {
    pub has_vcp_block: bool,
    pub vcp_codes: BTreeSet<u8>,
    pub input_sources: Vec<InputSource>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl ParsedCapabilities {
    /// Returns true if the capabilities string advertised a non-empty `vcp(...)` block
    /// that can safely gate secondary VCP probes.
    pub fn should_gate(&self) -> bool {
        self.has_vcp_block && !self.vcp_codes.is_empty()
    }

    /// Returns true if `code` was advertised in the `vcp(...)` block.
    pub fn supports(&self, code: u8) -> bool {
        self.vcp_codes.contains(&code)
    }
}

/// Parses all advertised VCP feature codes and `0x60(...)` input sources from a
/// DDC/CI capabilities string.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn parse_capabilities(caps: &str) -> ParsedCapabilities {
    let lower = caps.to_ascii_lowercase();
    let Some(vcp_start) = lower.find("vcp(") else {
        return ParsedCapabilities::default();
    };
    let slice = &lower[vcp_start + 4..];
    let sbytes = slice.as_bytes();

    let mut out = ParsedCapabilities {
        has_vcp_block: true,
        ..Default::default()
    };

    let mut i = 0usize;
    let mut depth = 1usize;
    let mut token_start: Option<usize> = None;
    let mut last_code: Option<u8> = None;
    let mut input_list_start: Option<usize> = None;

    while i < sbytes.len() && depth > 0 {
        let ch = sbytes[i];
        if depth == 1 {
            if ch.is_ascii_alphanumeric() {
                if token_start.is_none() {
                    token_start = Some(i);
                }
                i += 1;
                continue;
            }
            if let Some(start) = token_start.take() {
                let raw_tok = &slice[start..i];
                let hex_tok = raw_tok.trim_start_matches("0x");
                if let Ok(code) = u8::from_str_radix(hex_tok, 16) {
                    out.vcp_codes.insert(code);
                    last_code = Some(code);
                } else {
                    last_code = None;
                }
            }
            if ch == b'(' {
                depth += 1;
                if last_code == Some(0x60) && out.input_sources.is_empty() {
                    input_list_start = Some(i + 1);
                }
                last_code = None;
            } else if ch == b')' {
                depth -= 1;
                last_code = None;
            } else if !ch.is_ascii_whitespace() {
                last_code = None;
            }
            i += 1;
        } else {
            if ch == b'(' {
                depth += 1;
            } else if ch == b')' {
                depth -= 1;
                if depth == 1
                    && let Some(start) = input_list_start.take()
                {
                    let inner = &slice[start..i];
                    let mut seen = Vec::new();
                    for tok in inner.split_whitespace() {
                        let tok = tok.trim_start_matches("0x");
                        if let Ok(code) = u16::from_str_radix(tok, 16)
                            && !seen.contains(&code)
                        {
                            seen.push(code);
                            out.input_sources
                                .push(InputSource::new(code, input_code_label(code)));
                        }
                    }
                }
            }
            i += 1;
        }
    }

    out
}
