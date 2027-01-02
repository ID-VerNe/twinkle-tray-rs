//! Real Windows monitor backend using DisplayConfig, DXVA2 DDC/CI, `\\.\LCD` IOCTLs,
//! and GDI `SetDeviceGammaRamp`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Mutex, RwLock};
use std::time::Duration;

use tt_core::{
    clamp_percent, clamp_software_brightness, default_logger, default_quarantine_path,
    default_sentinel_path, get_volume_maximum, percent_to_raw, percent_to_sdr_nits,
    raw_to_percent_range, scale_volume, to_wide_null, unscale_volume, DdcQuarantine, DdcSentinel,
    MonitorInfo, MonitorType, WorkerConfig,
};

use windows::core::PCWSTR;
use windows::Win32::Devices::Display::{
    CapabilitiesRequestAndCapabilitiesReply, DestroyPhysicalMonitors, DisplayConfigGetDeviceInfo,
    DisplayConfigSetDeviceInfo, GetCapabilitiesStringLength, GetDisplayConfigBufferSizes,
    GetMonitorBrightness, GetMonitorContrast, GetNumberOfPhysicalMonitorsFromHMONITOR,
    GetPhysicalMonitorsFromHMONITOR, GetVCPFeatureAndVCPFeatureReply, QueryDisplayConfig,
    SetMonitorBrightness, SetMonitorContrast, SetVCPFeature,
    DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
    DISPLAYCONFIG_DEVICE_INFO_TYPE, DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_MODE_INFO,
    DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EXTERNAL, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DVI,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HD15, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SDR_WHITE_LEVEL, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
    DISPLAYCONFIG_TARGET_DEVICE_NAME, DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY, PHYSICAL_MONITOR,
    QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::{CloseHandle, GetLastError, BOOL, HANDLE, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateDCW, DeleteDC, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;

use crate::backend::{
    fallback_input_sources, parse_capabilities, parse_device_path, BackendError,
    BrightnessProbeState, HandleCache, LiveControlState, MonitorBackend, MonitorStateCache,
    ParsedCapabilities, StaticCapabilities,
};
use crate::wmi::WmiBrightnessSession;

/// VCP brightness code preference order matching Twinkle Tray's `determineBrightnessVCPCode`.
const VCP_BRIGHTNESS_CANDIDATES: [u8; 4] = [0x10, 0x13, 0x6B, 0x12];
const VCP_CONTRAST: u8 = 0x12;
const VCP_INPUT_SOURCE: u8 = 0x60;
const VCP_VOLUME: u8 = 0x62;
const VCP_MUTE: u8 = 0x8D;
const VCP_POWER_MODE: u8 = 0xD6;

/// Standard Windows display brightness IOCTLs for `\\.\LCD`.
const IOCTL_VIDEO_QUERY_SUPPORTED_BRIGHTNESS: u32 = 0x0023_0494;
const IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS: u32 = 0x0023_0498;
const IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS: u32 = 0x0023_049C;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct DisplayBrightness {
    display_policy: u8,
    ac_brightness: u8,
    dc_brightness: u8,
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn SetDeviceGammaRamp(hdc: HDC, lp_ramp: *const c_void) -> i32;
}

/// Internal DisplayConfig device info types matching `src/modules/windows-hdr/windows-hdr.cc`.
const DISPLAYCONFIG_DEVICE_INFO_SET_SDR_WHITE_LEVEL: i32 = 0xFFFF_FFEEu32 as i32;
const DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO_2: i32 = 15;
const ADVANCED_COLOR_MODE_HDR: u32 = 2;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct DisplayConfigSetSdrWhiteLevel {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    sdr_white_level: u32,
    final_value: u8,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct DisplayConfigGetAdvancedColorInfo2 {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    value: u32,
    color_encoding: u32,
    bits_per_color_channel: u32,
    active_color_mode: u32,
}

/// Internal tracking info for an enumerated Windows monitor.
#[derive(Clone)]
struct MonitorTarget {
    gdi_name: String,
    info: MonitorInfo,
    vcp_code: Option<u8>,
    use_high_level_ddc: bool,
    use_lcd_ioctl: bool,
    use_wmi_com: bool,
    path: DISPLAYCONFIG_PATH_INFO,
}

/// Descriptor for shared DDC/CI VCP setter execution on [`WindowsBackend`].
struct VcpWriteSpec {
    op: &'static str,
    vcp_code: u8,
    unsupported_feature: &'static str,
    error_op: &'static str,
    high_level_write: Option<fn(HANDLE, u32) -> bool>,
}

/// Real Windows monitor control backend.
pub struct WindowsBackend {
    sentinel: DdcSentinel,
    quarantine: DdcQuarantine,
    quarantined_ids: RwLock<BTreeSet<String>>,
    sequential_probe_candidates: Mutex<BTreeSet<String>>,
    config: RwLock<WorkerConfig>,
    targets: RwLock<Vec<MonitorTarget>>,
    state_cache: MonitorStateCache,
    handle_cache: HandleCache<PhysicalMonitorsGuard>,
    wmi_session: Mutex<Option<WmiBrightnessSession>>,
}

impl WindowsBackend {
    pub fn new() -> Self {
        let quarantine = DdcQuarantine::new(default_quarantine_path());
        let initial_quarantined: BTreeSet<String> = quarantine.monitor_ids().into_iter().collect();
        Self {
            sentinel: DdcSentinel::new(default_sentinel_path()),
            quarantine,
            quarantined_ids: RwLock::new(initial_quarantined),
            sequential_probe_candidates: Mutex::new(BTreeSet::new()),
            config: RwLock::new(WorkerConfig::default()),
            targets: RwLock::new(Vec::new()),
            state_cache: MonitorStateCache::new(),
            handle_cache: HandleCache::new(),
            wmi_session: Mutex::new(None),
        }
    }

    pub fn sentinel(&self) -> &DdcSentinel {
        &self.sentinel
    }

    pub fn quarantine(&self) -> &DdcQuarantine {
        &self.quarantine
    }

    fn ensure_ddc_allowed(&self, target: &MonitorTarget) -> Result<(), BackendError> {
        let cfg = self.config.read().unwrap_or_else(|p| p.into_inner());
        if cfg.is_ddc_disabled(&target.info.id, &target.info.key)
            || self.is_quarantined(&target.info.id, &target.info.key)
        {
            return Err(BackendError::unsupported(format!(
                "DDC/CI is disabled or quarantined for {}",
                target.info.name
            )));
        }
        Ok(())
    }

    fn update_target(&self, id: &str, f: impl FnOnce(&mut MonitorTarget)) {
        let mut targets = self.targets.write().unwrap_or_else(|p| p.into_inner());
        if let Some(t) = targets
            .iter_mut()
            .find(|t| t.info.id == id || t.info.key == id)
        {
            f(t);
        }
    }

    fn find_target_clone(&self, id: &str) -> Result<MonitorTarget, BackendError> {
        self.targets
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .find(|t| t.info.id == id || t.info.key == id)
            .cloned()
            .ok_or_else(|| BackendError::not_found(id))
    }

    fn with_physical_handle<T, F>(
        &self,
        target: &MonitorTarget,
        op: &str,
        mut f: F,
    ) -> Result<T, BackendError>
    where
        F: FnMut(HANDLE) -> Result<T, BackendError>,
    {
        let _guard = self.sentinel.guard(&target.info.id, op);
        self.handle_cache.with_handle(
            &target.info.id,
            || {
                let hmonitors = enumerate_hmonitors();
                let (hmonitor, _, _) = hmonitors
                    .get(&target.gdi_name)
                    .copied()
                    .ok_or_else(|| BackendError::not_found(&target.info.id))?;
                get_physical_monitors(hmonitor)
            },
            |phys| {
                let handle = phys
                    .monitors
                    .first()
                    .ok_or_else(|| BackendError::unsupported("no physical monitor handle"))?
                    .hPhysicalMonitor;
                f(handle)
            },
        )
    }

    fn execute_vcp_write<T>(
        &self,
        id: &str,
        spec: VcpWriteSpec,
        is_supported: impl FnOnce(&MonitorInfo) -> bool,
        prepare: impl FnOnce(&MonitorTarget) -> (u32, u32, T),
        update_live: impl FnOnce(&mut LiveControlState, &T),
        update_info: impl FnOnce(&mut MonitorInfo, &T),
    ) -> Result<T, BackendError> {
        let target = self.find_target_clone(id)?;
        self.ensure_ddc_allowed(&target)?;
        if !is_supported(&target.info) {
            return Err(BackendError::unsupported(format!(
                "monitor {} does not support {}",
                target.info.name, spec.unsupported_feature
            )));
        }

        let (raw, max, result) = prepare(&target);
        self.with_physical_handle(&target, spec.op, |handle| {
            let hl_ok = spec.high_level_write.is_some_and(|f| f(handle, raw));
            if hl_ok || unsafe { SetVCPFeature(handle, spec.vcp_code, raw) != 0 } {
                Ok(())
            } else {
                Err(ddcci_write_error(format!(
                    "DDC/CI {} failed for {}",
                    spec.error_op, target.info.name
                )))
            }
        })?;

        self.state_cache.update_live(&target.info.id, |live| {
            live.features.insert(spec.vcp_code, (raw, max));
            update_live(live, &result);
        });
        self.update_target(id, |t| {
            t.info.features.insert(spec.vcp_code, (raw, max));
            update_info(&mut t.info, &result);
        });
        Ok(result)
    }

    fn enumerate_with_mode(&self, mode: ProbeMode) -> Vec<MonitorInfo> {
        let config = self
            .config
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();

        // Invalidate cached WMI instance path on display re-enumeration.
        if let Ok(mut wmi) = self.wmi_session.lock()
            && let Some(session) = wmi.as_mut()
        {
            session.invalidate_instance_path();
        }

        let hmonitors = enumerate_hmonitors();
        let (paths, modes) = query_active_display_paths();
        let lcd_brightness = query_lcd_brightness();

        struct PendingDdcProbe {
            index: usize,
            monitor_id: String,
            hmonitor_raw: isize,
            vcp_override: Option<u8>,
            cached_brightness: Option<BrightnessProbeState>,
            cached_static: Option<StaticCapabilities>,
            cached_live: Option<LiveControlState>,
        }

        let mut targets = Vec::with_capacity(paths.len());
        let mut pending_probes: Vec<PendingDdcProbe> = Vec::new();

        for (idx, path) in paths.into_iter().enumerate() {
            let source_name = get_source_device_name(&path);
            let target_info = get_target_device_info(&path);

            let gdi_name = source_name.unwrap_or_default();
            let device_path = target_info
                .as_ref()
                .map(|t| t.device_path.clone())
                .unwrap_or_default();
            let friendly_name = target_info
                .as_ref()
                .map(|t| t.friendly_name.clone())
                .filter(|s| !s.is_empty());
            let output_tech = target_info.as_ref().map(|t| t.output_technology);
            let is_internal = output_tech.map(is_internal_output).unwrap_or(false);
            if config.hide_closed_lid && config.lid_closed && is_internal {
                continue;
            }
            let connector = output_tech
                .map(connector_label)
                .unwrap_or("Unknown")
                .to_string();
            let is_hdr = query_hdr_active(&path);
            let sdr_white_level_nits = if is_hdr {
                query_sdr_white_level_nits(&path)
            } else {
                None
            };

            let (id, key, hwid) = parse_device_path(&device_path, idx);
            let name = friendly_name.unwrap_or_else(|| {
                if is_internal {
                    "Built-in Display".to_string()
                } else if !gdi_name.is_empty() {
                    gdi_name.clone()
                } else {
                    format!("Display {}", idx + 1)
                }
            });

            let (position_x, position_y) = source_position_for_path(&path, &modes)
                .or_else(|| hmonitors.get(&gdi_name).map(|&(_, x, y)| (x, y)))
                .map(|(x, y)| (Some(x), Some(y)))
                .unwrap_or((None, None));

            let mut info = MonitorInfo {
                id,
                key,
                hwid,
                name,
                connector,
                brightness: 50,
                brightness_raw: 50,
                brightness_min: 0,
                brightness_max: 100,
                monitor_type: if is_internal {
                    MonitorType::Wmi
                } else {
                    MonitorType::DdcCi
                },
                supports_contrast: false,
                contrast: 50,
                is_hdr,
                sdr_white_level_nits,
                is_internal,
                disabled: false,
                position_x,
                position_y,
                gdi_device_name: (!gdi_name.is_empty()).then(|| gdi_name.clone()),
                ..Default::default()
            };

            let mut use_lcd_ioctl = false;
            let mut use_wmi_com = false;

            if is_internal {
                if let Some(level) = lcd_brightness {
                    info.brightness = level;
                    info.brightness_raw = u32::from(level);
                    info.brightness_min = 0;
                    info.brightness_max = 100;
                    info.monitor_type = MonitorType::Wmi;
                    use_lcd_ioctl = true;
                } else {
                    let wmi_level = {
                        let mut wmi_guard =
                            self.wmi_session.lock().unwrap_or_else(|p| p.into_inner());
                        let session = wmi_guard.get_or_insert_with(WmiBrightnessSession::new);
                        session.query_brightness()
                    };
                    if let Some(level) = wmi_level {
                        info.brightness = level;
                        info.brightness_raw = u32::from(level);
                        info.brightness_min = 0;
                        info.brightness_max = 100;
                        info.monitor_type = MonitorType::Wmi;
                        use_wmi_com = true;
                    }
                }
            }

            let target_idx = targets.len();
            if !use_lcd_ioctl && !use_wmi_com {
                let is_quarantined = self.is_quarantined(&info.id, &info.key);
                info.ddc_quarantined = is_quarantined;
                let ddc_blocked = config.is_ddc_disabled(&info.id, &info.key) || is_quarantined;
                if ddc_blocked {
                    info.disabled = true;
                    if is_hdr {
                        info.monitor_type = MonitorType::Hdr;
                    }
                } else if let Some(&(hmonitor, _, _)) = hmonitors.get(&gdi_name) {
                    let vcp_override = config.vcp_override(&info.id, &info.key);
                    let cached_brightness = self.state_cache.brightness_probe(&info.id);
                    if cached_brightness == Some(BrightnessProbeState::Unsupported)
                        && matches!(mode, ProbeMode::Fast | ProbeMode::DiscoverCapabilities)
                        && vcp_override.is_none()
                    {
                        if is_hdr {
                            info.monitor_type = MonitorType::Hdr;
                        } else if !is_internal {
                            info.disabled = true;
                        }
                    } else {
                        let (cached_static, cached_live) = self.state_cache.snapshot(&info.id);
                        let effective_brightness = if mode == ProbeMode::RefreshLive
                            && cached_brightness == Some(BrightnessProbeState::Unsupported)
                        {
                            None
                        } else {
                            cached_brightness
                        };
                        pending_probes.push(PendingDdcProbe {
                            index: target_idx,
                            monitor_id: info.id.clone(),
                            hmonitor_raw: hmonitor.0 as isize,
                            vcp_override,
                            cached_brightness: effective_brightness,
                            cached_static,
                            cached_live,
                        });
                    }
                } else if !is_internal {
                    info.disabled = true;
                }
            }

            targets.push(MonitorTarget {
                gdi_name,
                info,
                vcp_code: None,
                use_high_level_ddc: false,
                use_lcd_ioctl,
                use_wmi_com,
                path,
            });
        }

        // If a prior crash left multiple concurrent monitors active, probe those candidate
        // monitors sequentially on this startup pass to isolate any repeat crash to one display.
        let seq_candidates: BTreeSet<String> = {
            let mut guard = self
                .sequential_probe_candidates
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if !guard.is_empty()
                && pending_probes
                    .iter()
                    .any(|job| guard.contains(&job.monitor_id))
            {
                std::mem::take(&mut *guard)
            } else {
                BTreeSet::new()
            }
        };

        let (seq_probes, par_probes): (Vec<PendingDdcProbe>, Vec<PendingDdcProbe>) =
            if seq_candidates.is_empty() {
                (Vec::new(), pending_probes)
            } else {
                pending_probes
                    .into_iter()
                    .partition(|job| seq_candidates.contains(&job.monitor_id))
            };

        let mut probe_results: Vec<(usize, DdcProbeOutcome)> =
            Vec::with_capacity(seq_probes.len() + par_probes.len());

        let feature_filter = SecondaryFeatureFilter::from_config(&config);

        // Run isolated sequential candidate probes one at a time.
        for job in seq_probes {
            let hmon = HMONITOR(job.hmonitor_raw as *mut c_void);
            let res = probe_ddc_monitor(
                &self.sentinel,
                &job.monitor_id,
                hmon,
                mode,
                feature_filter,
                job.vcp_override,
                job.cached_brightness,
                job.cached_static.as_ref(),
                job.cached_live.as_ref(),
            );
            probe_results.push((job.index, res));
        }

        // Probe remaining external DDC/CI displays concurrently (1 scoped thread per display).
        if par_probes.len() <= 1 {
            for job in par_probes {
                let hmon = HMONITOR(job.hmonitor_raw as *mut c_void);
                let res = probe_ddc_monitor(
                    &self.sentinel,
                    &job.monitor_id,
                    hmon,
                    mode,
                    feature_filter,
                    job.vcp_override,
                    job.cached_brightness,
                    job.cached_static.as_ref(),
                    job.cached_live.as_ref(),
                );
                probe_results.push((job.index, res));
            }
        } else {
            let sentinel = &self.sentinel;
            let par_results: Vec<(usize, DdcProbeOutcome)> = std::thread::scope(|s| {
                let handles: Vec<_> = par_probes
                    .into_iter()
                    .map(|job| {
                        s.spawn(move || {
                            let hmon = HMONITOR(job.hmonitor_raw as *mut c_void);
                            let res = probe_ddc_monitor(
                                sentinel,
                                &job.monitor_id,
                                hmon,
                                mode,
                                feature_filter,
                                job.vcp_override,
                                job.cached_brightness,
                                job.cached_static.as_ref(),
                                job.cached_live.as_ref(),
                            );
                            (job.index, res)
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().unwrap_or((usize::MAX, DdcProbeOutcome::NoHandle)))
                    .collect()
            });
            probe_results.extend(par_results);
        }

        // Merge probe results back in exact DisplayConfig path order and seed handle/state caches.
        let mut probed_ddc_ids = BTreeSet::new();
        for (idx, outcome) in probe_results {
            let Some(target) = targets.get_mut(idx) else {
                continue;
            };
            let is_hdr = target.info.is_hdr;
            let is_internal = target.info.is_internal;
            match outcome {
                DdcProbeOutcome::Supported(ddc, phys) => {
                    self.handle_cache.insert(&target.info.id, phys);
                    probed_ddc_ids.insert(target.info.id.clone());
                    self.state_cache
                        .set_brightness_probe(target.info.id.clone(), ddc.brightness_state);
                    ddc.apply_to(&mut target.info);
                    if ddc.update_cache {
                        self.state_cache.upsert(
                            target.info.id.clone(),
                            ddc.static_caps,
                            ddc.live_state,
                        );
                    }
                    target.info.monitor_type = if is_hdr {
                        MonitorType::Hdr
                    } else {
                        MonitorType::DdcCi
                    };
                    target.vcp_code = ddc.vcp_code;
                    target.use_high_level_ddc = ddc.use_high_level;
                }
                DdcProbeOutcome::Unsupported => {
                    self.state_cache.set_brightness_probe(
                        target.info.id.clone(),
                        BrightnessProbeState::Unsupported,
                    );
                    if is_hdr {
                        target.info.monitor_type = MonitorType::Hdr;
                    } else if !is_internal {
                        target.info.disabled = true;
                    }
                }
                DdcProbeOutcome::NoHandle => {
                    if is_hdr {
                        target.info.monitor_type = MonitorType::Hdr;
                    } else if !is_internal {
                        target.info.disabled = true;
                    }
                }
            }
        }

        let mut active_ids = BTreeSet::new();
        for target in &mut targets {
            target.info.clamp_percentages();
            active_ids.insert(target.info.id.clone());
        }
        self.handle_cache.prune_inactive(&probed_ddc_ids);
        self.state_cache.prune_inactive(&active_ids);

        let result: Vec<MonitorInfo> = targets.iter().map(|t| t.info.clone()).collect();
        *self.targets.write().unwrap_or_else(|p| p.into_inner()) = targets;
        result
    }
}

impl Default for WindowsBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MonitorBackend for WindowsBackend {
    fn apply_config(&self, config: WorkerConfig) {
        let prev = self
            .config
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if prev.disabled_ddc_displays != config.disabled_ddc_displays
            || prev.user_vcp_overrides != config.user_vcp_overrides
        {
            let targets = self.targets.read().unwrap_or_else(|p| p.into_inner());
            for t in targets.iter() {
                let ddc_disabled_now = config.is_ddc_disabled(&t.info.id, &t.info.key);
                if prev.is_ddc_disabled(&t.info.id, &t.info.key) != ddc_disabled_now
                    || prev.vcp_override(&t.info.id, &t.info.key)
                        != config.vcp_override(&t.info.id, &t.info.key)
                {
                    self.state_cache.invalidate(&t.info.id);
                    if ddc_disabled_now {
                        self.handle_cache.remove(&t.info.id);
                    }
                }
            }
            for key in prev
                .disabled_ddc_displays
                .iter()
                .chain(config.disabled_ddc_displays.iter())
                .chain(prev.user_vcp_overrides.keys())
                .chain(config.user_vcp_overrides.keys())
            {
                self.state_cache.invalidate(key);
            }
            for key in &config.disabled_ddc_displays {
                self.handle_cache.remove(key);
            }
        }
        *self.config.write().unwrap_or_else(|p| p.into_inner()) = config;
    }

    fn quarantine_monitor(&self, monitor_id: &str) {
        self.quarantined_ids
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(monitor_id.to_string());
        self.state_cache.invalidate(monitor_id);
        self.handle_cache.remove(monitor_id);
    }

    fn clear_quarantine(&self, monitor_id: &str) -> bool {
        let _ = self.quarantine.remove(monitor_id);
        let removed = self
            .quarantined_ids
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .remove(monitor_id);
        self.state_cache.invalidate(monitor_id);
        default_logger().info(
            "tt-monitor",
            &format!("Cleared DDC/CI quarantine for '{monitor_id}' (was_quarantined={removed})"),
        );
        removed
    }

    fn is_quarantined(&self, id: &str, key: &str) -> bool {
        let q = self
            .quarantined_ids
            .read()
            .unwrap_or_else(|p| p.into_inner());
        q.contains(id) || (!key.is_empty() && q.contains(key))
    }

    fn set_sequential_probe_candidates(&self, monitor_ids: BTreeSet<String>) {
        *self
            .sequential_probe_candidates
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = monitor_ids;
    }

    fn enumerate(&self, include_capabilities: bool) -> Vec<MonitorInfo> {
        let mode = if include_capabilities {
            ProbeMode::DiscoverCapabilities
        } else {
            ProbeMode::Fast
        };
        self.enumerate_with_mode(mode)
    }

    fn refresh_all(&self) -> Vec<MonitorInfo> {
        // Explicit manual refresh clears cached StaticCapabilities (retaining LiveControlState)
        // so transient boot/wake capability probe failures self-heal without an app restart.
        self.state_cache.clear_static_caps();
        self.enumerate_with_mode(ProbeMode::RefreshLive)
    }

    fn set_brightness(&self, id: &str, value: u8) -> Result<(u8, u32), BackendError> {
        let clamped = clamp_percent(i32::from(value));
        let target = self.find_target_clone(id)?;

        let (applied, raw) = if target.use_lcd_ioctl {
            set_lcd_brightness(clamped)?;
            (clamped, u32::from(clamped))
        } else if target.use_wmi_com {
            let mut wmi_guard = self.wmi_session.lock().unwrap_or_else(|p| p.into_inner());
            let session = wmi_guard.get_or_insert_with(WmiBrightnessSession::new);
            session.set_brightness(clamped).map_err(BackendError::io)?;
            (clamped, u32::from(clamped))
        } else {
            self.ensure_ddc_allowed(&target)?;
            let vcp_override = self
                .config
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .vcp_override(&target.info.id, &target.info.key);
            let raw = percent_to_raw(
                clamped,
                target.info.brightness_min,
                target.info.effective_max(),
            );
            self.with_physical_handle(&target, "set_brightness", |handle| {
                let ok = if let Some(code) = vcp_override {
                    unsafe { SetVCPFeature(handle, code, raw) != 0 }
                } else if target.use_high_level_ddc {
                    unsafe { SetMonitorBrightness(handle, raw) != 0 }
                } else {
                    let code = target.vcp_code.unwrap_or(0x10);
                    unsafe { SetVCPFeature(handle, code, raw) != 0 }
                };
                if ok {
                    Ok((clamped, raw))
                } else {
                    Err(ddcci_write_error(format!(
                        "DDC/CI SetBrightness failed for {}",
                        target.info.name
                    )))
                }
            })?
        };

        self.update_target(id, |t| {
            t.info.brightness = applied;
            t.info.brightness_raw = raw;
        });
        Ok((applied, raw))
    }

    fn set_contrast(&self, id: &str, value: u8) -> Result<(u8, u32, u32), BackendError> {
        let clamped = clamp_percent(i32::from(value));
        self.execute_vcp_write(
            id,
            VcpWriteSpec {
                op: "set_contrast",
                vcp_code: VCP_CONTRAST,
                unsupported_feature: "contrast control",
                error_op: "SetContrast",
                high_level_write: Some(|handle, raw| unsafe {
                    SetMonitorContrast(handle, raw) != 0
                }),
            },
            |info| info.supports_contrast,
            |target| {
                let (contrast_min, contrast_max) =
                    self.state_cache.contrast_bounds(&target.info.id);
                let raw = percent_to_raw(clamped, contrast_min, contrast_max);
                (raw, contrast_max, (clamped, raw, contrast_max))
            },
            |live, &(clamped, _, _)| live.contrast = clamped,
            |info, &(clamped, _, _)| info.contrast = clamped,
        )
    }

    fn set_volume(&self, id: &str, value: u8) -> Result<(u8, u32, u32), BackendError> {
        let clamped = clamp_percent(i32::from(value));
        let (target_id, clamped, raw, vol_max) = self.execute_vcp_write(
            id,
            VcpWriteSpec {
                op: "set_volume",
                vcp_code: VCP_VOLUME,
                unsupported_feature: "volume control",
                error_op: "SetVolume",
                high_level_write: None,
            },
            |info| info.supports_volume,
            |target| {
                let vol_max =
                    get_volume_maximum(u32::from(target.info.volume), target.info.volume_max, None);
                let raw = scale_volume(
                    f64::from(clamped),
                    u32::from(target.info.volume),
                    vol_max,
                    None,
                    0.0,
                    100.0,
                );
                (
                    raw,
                    vol_max,
                    (target.info.id.clone(), clamped, raw, vol_max),
                )
            },
            |live, &(_, clamped, _, _)| live.volume = clamped,
            |info, &(_, clamped, _, vol_max)| {
                info.volume = clamped;
                info.volume_max = vol_max;
            },
        )?;
        self.state_cache.update_volume_max(&target_id, vol_max);
        Ok((clamped, raw, vol_max))
    }

    fn set_mute(&self, id: &str, muted: bool) -> Result<u32, BackendError> {
        self.execute_vcp_write(
            id,
            VcpWriteSpec {
                op: "set_mute",
                vcp_code: VCP_MUTE,
                unsupported_feature: "mute control",
                error_op: "SetMute",
                high_level_write: None,
            },
            |info| info.supports_mute,
            |_| {
                let raw = if muted { 1 } else { 2 };
                (raw, 2, raw)
            },
            |live, _| live.muted = muted,
            |info, _| info.muted = muted,
        )
    }

    fn set_input(&self, id: &str, code: u16) -> Result<u32, BackendError> {
        self.execute_vcp_write(
            id,
            VcpWriteSpec {
                op: "set_input",
                vcp_code: VCP_INPUT_SOURCE,
                unsupported_feature: "input switching",
                error_op: "SetInput",
                high_level_write: None,
            },
            |info| info.supports_input,
            |_| {
                let raw = u32::from(code);
                (raw, 0xFF, raw)
            },
            |live, _| live.current_input = Some(code),
            |info, _| info.current_input = Some(code),
        )
    }

    fn set_power(&self, id: &str, on: bool) -> Result<u32, BackendError> {
        self.execute_vcp_write(
            id,
            VcpWriteSpec {
                op: "set_power",
                vcp_code: VCP_POWER_MODE,
                unsupported_feature: "power control",
                error_op: "SetPower",
                high_level_write: None,
            },
            |info| info.supports_power,
            |_| {
                let power_off_val = self
                    .config
                    .read()
                    .unwrap_or_else(|p| p.into_inner())
                    .effective_power_off_value();
                let raw = if on { 1 } else { power_off_val };
                (raw, 5, raw)
            },
            |live, _| live.power_on = on,
            |info, _| info.power_on = on,
        )
    }

    fn set_sdr_white_level(&self, id: &str, percent: u8) -> Result<(u8, u32), BackendError> {
        let target = self.find_target_clone(id)?;
        if !target.info.is_hdr {
            return Err(BackendError::unsupported(format!(
                "monitor {} is not in HDR mode",
                target.info.name
            )));
        }
        let clamped = clamp_percent(i32::from(percent));
        let mut nits = percent_to_sdr_nits(clamped).round() as i32;
        nits = nits.clamp(80, 480);
        if nits % 4 != 0 {
            nits += 4 - (nits % 4);
        }
        let sdr_white_level = (nits as u32) * 1000 / 80;
        let req = DisplayConfigSetSdrWhiteLevel {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(
                    DISPLAYCONFIG_DEVICE_INFO_SET_SDR_WHITE_LEVEL,
                ),
                size: size_of::<DisplayConfigSetSdrWhiteLevel>() as u32,
                adapterId: target.path.targetInfo.adapterId,
                id: target.path.targetInfo.id,
            },
            sdr_white_level,
            final_value: 1,
        };
        let res = unsafe { DisplayConfigSetDeviceInfo(&req.header) };
        if res != 0 {
            return Err(BackendError::io(format!(
                "DisplayConfigSetDeviceInfo(SET_SDR_WHITE_LEVEL) failed with status {res}"
            )));
        }
        self.update_target(id, |t| {
            t.info.sdr_white_level_nits = Some(nits as f32);
        });
        Ok((clamped, nits as u32))
    }

    fn set_gamma_brightness(&self, id: &str, percent: u8) -> Result<(u8, u32), BackendError> {
        let target = self.find_target_clone(id)?;
        let clamped = clamp_software_brightness(i32::from(percent));
        apply_gamma_ramp(&target.gdi_name, clamped)?;
        self.update_target(id, |t| {
            t.info.gamma_brightness = Some(clamped);
        });
        Ok((clamped, u32::from(clamped)))
    }

    fn get_vcp_feature(&self, id: &str, code: u8) -> Result<(u32, u32), BackendError> {
        let target = self.find_target_clone(id)?;
        self.ensure_ddc_allowed(&target)?;
        let res = self.with_physical_handle(&target, "get_vcp_feature", |handle| {
            let mut cur = 0u32;
            let mut max = 0u32;
            let ok = unsafe {
                GetVCPFeatureAndVCPFeatureReply(handle, code, None, &mut cur, Some(&mut max)) != 0
            };
            if ok {
                Ok((cur, max))
            } else {
                Err(ddcci_write_error(format!(
                    "GetVCPFeature(0x{code:02X}) failed for {}",
                    target.info.name
                )))
            }
        })?;
        self.state_cache.update_live(&target.info.id, |live| {
            live.features.insert(code, res);
        });
        self.update_target(id, |t| {
            t.info.features.insert(code, res);
        });
        Ok(res)
    }

    fn set_vcp_feature(&self, id: &str, code: u8, value: u16) -> Result<(u32, u32), BackendError> {
        let target = self.find_target_clone(id)?;
        self.ensure_ddc_allowed(&target)?;
        let val = u32::from(value);
        self.with_physical_handle(&target, "set_vcp_feature", |handle| {
            let ok = unsafe { SetVCPFeature(handle, code, val) != 0 };
            if ok {
                Ok(())
            } else {
                Err(ddcci_write_error(format!(
                    "SetVCPFeature(0x{code:02X}, {value}) failed for {}",
                    target.info.name
                )))
            }
        })?;
        let max = target
            .info
            .features
            .get(&code)
            .map(|&(_, m)| m)
            .unwrap_or(100);
        self.state_cache.update_live(&target.info.id, |live| {
            live.features.insert(code, (val, max));
        });
        self.update_target(id, |t| {
            t.info.features.insert(code, (val, max));
        });
        Ok((val, max))
    }
}

/// Win32 DXVA2/I2C error codes indicating transient DDC/CI bus/framing failures.
const ERROR_GRAPHICS_I2C_ERROR_TRANSMITTING_DATA: u32 = 0xC026_2582;
const ERROR_GRAPHICS_DDCCI_INVALID_MESSAGE_COMMAND: u32 = 0xC026_2589;
const ERROR_GRAPHICS_DDCCI_INVALID_MESSAGE_CHECKSUM: u32 = 0xC026_258B;

const DDCCI_RETRY_MAX_ATTEMPTS: usize = 3;
const DDCCI_RETRY_DELAY: Duration = Duration::from_millis(50);

/// Returns `true` if `win32_err` is a transient Win32 DDC/CI I2C or framing error
/// (`0xC0262582`, `0xC0262589`..=`0xC026258B`).
fn is_transient_ddcci_error(win32_err: u32) -> bool {
    win32_err == ERROR_GRAPHICS_I2C_ERROR_TRANSMITTING_DATA
        || (ERROR_GRAPHICS_DDCCI_INVALID_MESSAGE_COMMAND
            ..=ERROR_GRAPHICS_DDCCI_INVALID_MESSAGE_CHECKSUM)
            .contains(&win32_err)
}

fn last_win32_error() -> u32 {
    unsafe { GetLastError().0 }
}

fn ddcci_write_error(msg: String) -> BackendError {
    if is_transient_ddcci_error(last_win32_error()) {
        BackendError::transient_io(msg)
    } else {
        BackendError::io(msg)
    }
}

/// Retries a DXVA2 read operation up to `DDCCI_RETRY_MAX_ATTEMPTS` times when it fails
/// with a transient Win32 DDC/CI error, stopping immediately on non-transient errors.
/// Returns `Ok(val)` on success, or `Err(had_transient)` on failure.
fn retry_transient_ddcci_with_sleep<T>(
    mut op: impl FnMut() -> Result<T, u32>,
    mut sleep_fn: impl FnMut(Duration),
) -> Result<T, bool> {
    let mut saw_transient = false;
    for attempt in 0..DDCCI_RETRY_MAX_ATTEMPTS {
        match op() {
            Ok(v) => return Ok(v),
            Err(code) if is_transient_ddcci_error(code) => {
                saw_transient = true;
                if attempt + 1 < DDCCI_RETRY_MAX_ATTEMPTS {
                    sleep_fn(DDCCI_RETRY_DELAY);
                }
            }
            Err(_) => return Err(saw_transient),
        }
    }
    Err(saw_transient)
}

fn retry_transient_ddcci<T>(op: impl FnMut() -> Result<T, u32>) -> Result<T, bool> {
    retry_transient_ddcci_with_sleep(op, std::thread::sleep)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeMode {
    Fast,
    DiscoverCapabilities,
    RefreshLive,
}

enum DdcProbeOutcome {
    Supported(DdcProbeResult, PhysicalMonitorsGuard),
    Unsupported,
    NoHandle,
}

struct DdcProbeResult {
    brightness: u8,
    raw: u32,
    min: u32,
    max: u32,
    use_high_level: bool,
    vcp_code: Option<u8>,
    brightness_state: BrightnessProbeState,
    update_cache: bool,
    static_caps: StaticCapabilities,
    live_state: LiveControlState,
}

impl DdcProbeResult {
    fn apply_to(&self, info: &mut MonitorInfo) {
        info.brightness = self.brightness;
        info.brightness_raw = self.raw;
        info.brightness_min = self.min;
        info.brightness_max = self.max;
        info.brightness_vcp_code = self.vcp_code;
        info.supports_contrast = self.static_caps.supports_contrast;
        info.contrast = self.live_state.contrast;
        info.supports_volume = self.static_caps.supports_volume;
        info.volume = self.live_state.volume;
        info.volume_max = self.static_caps.volume_max;
        info.supports_mute = self.static_caps.supports_mute;
        info.muted = self.live_state.muted;
        info.supports_power = self.static_caps.supports_power;
        info.power_on = self.live_state.power_on;
        info.supports_input = self.static_caps.supports_input;
        info.current_input = self.live_state.current_input;
        info.inputs = self.static_caps.inputs.clone();
        info.features = self.live_state.features.clone();
    }
}

fn read_high_level_brightness(handle: HANDLE) -> Result<(u32, u32, u32), bool> {
    retry_transient_ddcci(|| {
        let mut min_b = 0u32;
        let mut cur_b = 0u32;
        let mut max_b = 0u32;
        let ok = unsafe { GetMonitorBrightness(handle, &mut min_b, &mut cur_b, &mut max_b) != 0 };
        if ok && max_b > 0 {
            Ok((min_b, cur_b, max_b))
        } else if ok {
            Err(0)
        } else {
            Err(last_win32_error())
        }
    })
}

fn read_vcp_checked(handle: HANDLE, code: u8) -> Result<(u32, u32), bool> {
    retry_transient_ddcci(|| {
        let mut cur = 0u32;
        let mut max = 0u32;
        let ok = unsafe {
            GetVCPFeatureAndVCPFeatureReply(handle, code, None, &mut cur, Some(&mut max)) != 0
        };
        if ok {
            Ok((cur, max))
        } else {
            Err(last_win32_error())
        }
    })
}

fn read_vcp(handle: HANDLE, code: u8) -> Option<(u32, u32)> {
    read_vcp_checked(handle, code).ok()
}

fn read_capabilities_string_checked(handle: HANDLE) -> Result<String, bool> {
    retry_transient_ddcci(|| {
        let mut len = 0u32;
        let ok = unsafe { GetCapabilitiesStringLength(handle, &mut len) != 0 };
        if !ok {
            return Err(last_win32_error());
        }
        if len == 0 || len > 16_384 {
            return Err(0);
        }
        let mut buf = vec![0u8; len as usize];
        let ok = unsafe { CapabilitiesRequestAndCapabilitiesReply(handle, &mut buf) != 0 };
        if !ok {
            return Err(last_win32_error());
        }
        let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        Ok(String::from_utf8_lossy(&buf[..nul]).into_owned())
    })
}

fn read_contrast_bounds_checked(handle: HANDLE) -> Result<(u32, u32, u32), bool> {
    let hl_res = retry_transient_ddcci(|| {
        let mut min_c = 0u32;
        let mut cur_c = 0u32;
        let mut max_c = 0u32;
        let ok = unsafe { GetMonitorContrast(handle, &mut min_c, &mut cur_c, &mut max_c) != 0 };
        if ok && max_c > 0 {
            Ok((min_c, cur_c, max_c))
        } else if ok {
            Err(0)
        } else {
            Err(last_win32_error())
        }
    });
    if let Ok(bounds) = hl_res {
        return Ok(bounds);
    }
    let hl_transient = hl_res.err().unwrap_or(false);
    match read_vcp_checked(handle, VCP_CONTRAST) {
        Ok((cur, mx)) if mx > 0 => Ok((0, cur, mx)),
        Ok(_) => Err(hl_transient),
        Err(vcp_transient) => Err(hl_transient || vcp_transient),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BrightnessProbeHit {
    brightness: u8,
    raw: u32,
    min: u32,
    max: u32,
    use_high_level: bool,
    vcp_code: Option<u8>,
    state: BrightnessProbeState,
}

fn probe_brightness_transport(
    vcp_override: Option<u8>,
    cached_brightness: Option<BrightnessProbeState>,
    brightness_features: &mut BTreeMap<u8, (u32, u32)>,
    mut read_hl: impl FnMut() -> Option<(u32, u32, u32)>,
    mut read_vcp_fn: impl FnMut(u8) -> Option<(u32, u32)>,
) -> Option<BrightnessProbeHit> {
    // 0. Prefer any user-configured VCP brightness override over DXVA2 high-level and defaults.
    if let Some(code) = vcp_override
        && let Some((cur, mx)) = read_vcp_fn(code)
        && mx > 0
    {
        brightness_features.insert(code, (cur, mx));
        let pct = raw_to_percent_range(cur, 0, mx);
        return Some(BrightnessProbeHit {
            brightness: pct,
            raw: cur,
            min: 0,
            max: mx,
            use_high_level: false,
            vcp_code: Some(code),
            state: BrightnessProbeState::Vcp(code),
        });
    }

    // 1. Try cached brightness transport first when no override is configured.
    let mut tried_high_level = false;
    let mut tried_vcp: Option<u8> = None;
    if vcp_override.is_none() {
        match cached_brightness {
            Some(BrightnessProbeState::HighLevel) => {
                tried_high_level = true;
                if let Some((min_b, cur_b, max_b)) = read_hl()
                    && max_b > 0
                {
                    let pct = raw_to_percent_range(cur_b, min_b, max_b);
                    brightness_features.insert(0x10, (cur_b, max_b));
                    return Some(BrightnessProbeHit {
                        brightness: pct,
                        raw: cur_b,
                        min: min_b,
                        max: max_b,
                        use_high_level: true,
                        vcp_code: Some(0x10),
                        state: BrightnessProbeState::HighLevel,
                    });
                }
            }
            Some(BrightnessProbeState::Vcp(code)) => {
                tried_vcp = Some(code);
                if let Some((cur, mx)) = read_vcp_fn(code)
                    && mx > 0
                {
                    brightness_features.insert(code, (cur, mx));
                    let pct = raw_to_percent_range(cur, 0, mx);
                    return Some(BrightnessProbeHit {
                        brightness: pct,
                        raw: cur,
                        min: 0,
                        max: mx,
                        use_high_level: false,
                        vcp_code: Some(code),
                        state: BrightnessProbeState::Vcp(code),
                    });
                }
            }
            Some(BrightnessProbeState::Unsupported) | None => {}
        }
    }

    // 2. Fallback waterfall: try high-level DXVA2 GetMonitorBrightness (unless already tried).
    if !tried_high_level
        && let Some((min_b, cur_b, max_b)) = read_hl()
        && max_b > 0
    {
        let pct = raw_to_percent_range(cur_b, min_b, max_b);
        brightness_features.insert(0x10, (cur_b, max_b));
        return Some(BrightnessProbeHit {
            brightness: pct,
            raw: cur_b,
            min: min_b,
            max: max_b,
            use_high_level: true,
            vcp_code: Some(0x10),
            state: BrightnessProbeState::HighLevel,
        });
    }

    // 3. Fallback to low-level VCP feature scan in Twinkle Tray's priority order.
    for code in VCP_BRIGHTNESS_CANDIDATES {
        if tried_vcp == Some(code) {
            continue;
        }
        if let Some((cur, mx)) = read_vcp_fn(code)
            && mx > 0
        {
            brightness_features.insert(code, (cur, mx));
            let pct = raw_to_percent_range(cur, 0, mx);
            return Some(BrightnessProbeHit {
                brightness: pct,
                raw: cur,
                min: 0,
                max: mx,
                use_high_level: false,
                vcp_code: Some(code),
                state: BrightnessProbeState::Vcp(code),
            });
        }
    }

    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SecondaryFeatureFilter {
    contrast: bool,
    volume: bool,
    input: bool,
    power: bool,
}

impl SecondaryFeatureFilter {
    const ALL: Self = Self {
        contrast: true,
        volume: true,
        input: true,
        power: true,
    };

    fn from_config(cfg: &WorkerConfig) -> Self {
        Self {
            contrast: cfg.enable_contrast,
            volume: cfg.enable_volume,
            input: cfg.enable_input_switch,
            power: cfg.enable_power,
        }
    }
}

enum SecondaryProbeTarget<'a> {
    Cached(SecondaryFeatureFilter),
    Discover(&'a ParsedCapabilities),
}

/// Probes all five secondary VCP controls (`0x12` contrast, `0x62` volume, `0x8D` mute,
/// `0xD6` power mode, `0x60` input source) in exact order for both cached live refreshes
/// (filtered by enabled `WorkerConfig` secondary features) and uncached capability discovery.
fn probe_secondary_vcp_controls(
    target: SecondaryProbeTarget<'_>,
    static_caps: &mut StaticCapabilities,
    live_state: &mut LiveControlState,
    mut read_contrast: impl FnMut() -> Option<(u32, u32, u32)>,
    mut read_vcp_fn: impl FnMut(u8) -> Option<(u32, u32)>,
) {
    let should_probe = |cached_flag: bool, feature_enabled: bool, code: u8| match target {
        SecondaryProbeTarget::Cached(_) => cached_flag && feature_enabled,
        SecondaryProbeTarget::Discover(parsed) => !parsed.should_gate() || parsed.supports(code),
    };
    let filter = match target {
        SecondaryProbeTarget::Cached(f) => f,
        SecondaryProbeTarget::Discover(_) => SecondaryFeatureFilter::ALL,
    };
    let is_discover = matches!(target, SecondaryProbeTarget::Discover(_));

    // Contrast (0x12)
    if should_probe(static_caps.supports_contrast, filter.contrast, VCP_CONTRAST)
        && let Some((min_c, cur_c, max_c)) = read_contrast()
    {
        if is_discover {
            static_caps.supports_contrast = true;
        }
        static_caps.contrast_min = min_c;
        static_caps.contrast_max = max_c;
        live_state.contrast = raw_to_percent_range(cur_c, min_c, max_c);
        live_state.features.insert(VCP_CONTRAST, (cur_c, max_c));
    }

    // Volume (0x62)
    if should_probe(static_caps.supports_volume, filter.volume, VCP_VOLUME)
        && let Some((cur, mx)) = read_vcp_fn(VCP_VOLUME)
    {
        let eff_max = get_volume_maximum(cur, mx, None);
        if eff_max > 0 {
            if is_discover {
                static_caps.supports_volume = true;
            }
            static_caps.volume_max = eff_max;
            live_state.volume = unscale_volume(cur as f64, eff_max, None, 0.0, 100.0).round() as u8;
            live_state.features.insert(VCP_VOLUME, (cur, eff_max));
        }
    }

    // Mute (0x8D)
    if should_probe(static_caps.supports_mute, filter.volume, VCP_MUTE)
        && let Some((cur, mx)) = read_vcp_fn(VCP_MUTE)
    {
        if is_discover {
            static_caps.supports_mute = true;
        }
        live_state.muted = cur == 1;
        live_state.features.insert(VCP_MUTE, (cur, mx.max(2)));
    }

    // Power mode (0xD6)
    if should_probe(static_caps.supports_power, filter.power, VCP_POWER_MODE)
        && let Some((cur, mx)) = read_vcp_fn(VCP_POWER_MODE)
    {
        if is_discover {
            static_caps.supports_power = true;
        }
        live_state.power_on = cur == 1;
        live_state.features.insert(VCP_POWER_MODE, (cur, mx.max(5)));
    }

    // Input source (0x60) — prefer capabilities string inputs, falling back to direct
    // VCP 0x60 probe with common MCCS input codes when capability replies omit `60(...)`.
    if should_probe(static_caps.supports_input, filter.input, VCP_INPUT_SOURCE) {
        let has_parsed_inputs = match target {
            SecondaryProbeTarget::Discover(parsed) if !parsed.input_sources.is_empty() => {
                static_caps.inputs = parsed.input_sources.clone();
                static_caps.supports_input = true;
                true
            }
            _ => false,
        };
        if let Some((cur, mx)) = read_vcp_fn(VCP_INPUT_SOURCE) {
            if is_discover && !has_parsed_inputs {
                static_caps.inputs = fallback_input_sources(cur as u16);
                static_caps.supports_input = true;
            }
            live_state.current_input = Some(cur as u16);
            live_state
                .features
                .insert(VCP_INPUT_SOURCE, (cur, mx.max(0xFF)));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn probe_ddc_monitor(
    sentinel: &DdcSentinel,
    monitor_id: &str,
    hmonitor: HMONITOR,
    mode: ProbeMode,
    feature_filter: SecondaryFeatureFilter,
    vcp_override: Option<u8>,
    cached_brightness: Option<BrightnessProbeState>,
    cached_static: Option<&StaticCapabilities>,
    cached_live: Option<&LiveControlState>,
) -> DdcProbeOutcome {
    let _guard = sentinel.guard(monitor_id, "probe_ddc");
    let Ok(phys) = get_physical_monitors(hmonitor) else {
        return DdcProbeOutcome::NoHandle;
    };
    let Some(first_phys) = phys.monitors.first() else {
        return DdcProbeOutcome::NoHandle;
    };
    let handle = first_phys.hPhysicalMonitor;
    let mut brightness_features = BTreeMap::new();

    let Some(hit) = probe_brightness_transport(
        vcp_override,
        cached_brightness,
        &mut brightness_features,
        || read_high_level_brightness(handle).ok(),
        |code| read_vcp(handle, code),
    ) else {
        return DdcProbeOutcome::Unsupported;
    };

    // Fast path: reuse cached static capabilities + live control state when available
    // during routine fast refreshes, or during DiscoverCapabilities when discovery completed cleanly.
    if let Some(sc) = cached_static {
        match mode {
            ProbeMode::Fast => {
                let mut live = cached_live.cloned().unwrap_or_default();
                for (k, v) in brightness_features {
                    live.features.insert(k, v);
                }
                return DdcProbeOutcome::Supported(
                    DdcProbeResult {
                        brightness: hit.brightness,
                        raw: hit.raw,
                        min: hit.min,
                        max: hit.max,
                        use_high_level: hit.use_high_level,
                        vcp_code: hit.vcp_code,
                        brightness_state: hit.state,
                        update_cache: false,
                        static_caps: sc.clone(),
                        live_state: live,
                    },
                    phys,
                );
            }
            ProbeMode::DiscoverCapabilities if sc.discovery_complete => {
                let mut live = cached_live.cloned().unwrap_or_default();
                for (k, v) in brightness_features {
                    live.features.insert(k, v);
                }
                return DdcProbeOutcome::Supported(
                    DdcProbeResult {
                        brightness: hit.brightness,
                        raw: hit.raw,
                        min: hit.min,
                        max: hit.max,
                        use_high_level: hit.use_high_level,
                        vcp_code: hit.vcp_code,
                        brightness_state: hit.state,
                        update_cache: false,
                        static_caps: sc.clone(),
                        live_state: live,
                    },
                    phys,
                );
            }
            ProbeMode::RefreshLive if sc.discovery_complete => {
                let mut static_caps = sc.clone();
                let mut live = cached_live.cloned().unwrap_or_default();
                for (k, v) in brightness_features {
                    live.features.insert(k, v);
                }
                probe_secondary_vcp_controls(
                    SecondaryProbeTarget::Cached(feature_filter),
                    &mut static_caps,
                    &mut live,
                    || read_contrast_bounds_checked(handle).ok(),
                    |code| read_vcp(handle, code),
                );
                return DdcProbeOutcome::Supported(
                    DdcProbeResult {
                        brightness: hit.brightness,
                        raw: hit.raw,
                        min: hit.min,
                        max: hit.max,
                        use_high_level: hit.use_high_level,
                        vcp_code: hit.vcp_code,
                        brightness_state: hit.state,
                        update_cache: true,
                        static_caps,
                        live_state: live,
                    },
                    phys,
                );
            }
            ProbeMode::DiscoverCapabilities | ProbeMode::RefreshLive => {
                // Previous discovery was incomplete/transiently failed: fall through to re-probe.
            }
        }
    }

    let mut static_caps = StaticCapabilities::default();
    let mut live_state = cached_live.cloned().unwrap_or_default();
    for (k, v) in brightness_features {
        live_state.features.insert(k, v);
    }
    let mut update_cache = false;

    if matches!(
        mode,
        ProbeMode::DiscoverCapabilities | ProbeMode::RefreshLive
    ) {
        update_cache = true;
        // Read capabilities string FIRST to gate secondary VCP probes.
        let had_transient_failure = std::cell::Cell::new(false);
        // Falls back to direct VCP probing when capabilities are absent or omit `vcp(...)`.
        let parsed: ParsedCapabilities = match read_capabilities_string_checked(handle) {
            Ok(caps) => parse_capabilities(&caps),
            Err(transient) => {
                if transient {
                    had_transient_failure.set(true);
                }
                ParsedCapabilities::default()
            }
        };

        probe_secondary_vcp_controls(
            SecondaryProbeTarget::Discover(&parsed),
            &mut static_caps,
            &mut live_state,
            || match read_contrast_bounds_checked(handle) {
                Ok(v) => Some(v),
                Err(transient) => {
                    if transient {
                        had_transient_failure.set(true);
                    }
                    None
                }
            },
            |code| match read_vcp_checked(handle, code) {
                Ok(v) => Some(v),
                Err(transient) => {
                    if transient {
                        had_transient_failure.set(true);
                    }
                    None
                }
            },
        );
        static_caps.discovery_complete = !had_transient_failure.get();
    }

    DdcProbeOutcome::Supported(
        DdcProbeResult {
            brightness: hit.brightness,
            raw: hit.raw,
            min: hit.min,
            max: hit.max,
            use_high_level: hit.use_high_level,
            vcp_code: hit.vcp_code,
            brightness_state: hit.state,
            update_cache,
            static_caps,
            live_state,
        },
        phys,
    )
}

/// RAII wrapper ensuring `DestroyPhysicalMonitors` is always called.
struct PhysicalMonitorsGuard {
    monitors: Vec<PHYSICAL_MONITOR>,
}

// SAFETY: DXVA2 physical monitor handles are kernel handles valid across threads when
// access per monitor is serialized, which `HandleCache`'s per-monitor `Mutex` guarantees.
unsafe impl Send for PhysicalMonitorsGuard {}

impl Drop for PhysicalMonitorsGuard {
    fn drop(&mut self) {
        if !self.monitors.is_empty() {
            unsafe {
                let _ = DestroyPhysicalMonitors(&self.monitors);
            }
        }
    }
}

fn get_physical_monitors(hmonitor: HMONITOR) -> Result<PhysicalMonitorsGuard, BackendError> {
    let mut count = 0u32;
    unsafe {
        GetNumberOfPhysicalMonitorsFromHMONITOR(hmonitor, &mut count).map_err(|e| {
            BackendError::io(format!("GetNumberOfPhysicalMonitorsFromHMONITOR: {e}"))
        })?;
    }
    if count == 0 {
        return Ok(PhysicalMonitorsGuard {
            monitors: Vec::new(),
        });
    }
    let mut monitors: Vec<PHYSICAL_MONITOR> = vec![PHYSICAL_MONITOR::default(); count as usize];
    unsafe {
        GetPhysicalMonitorsFromHMONITOR(hmonitor, &mut monitors)
            .map_err(|e| BackendError::io(format!("GetPhysicalMonitorsFromHMONITOR: {e}")))?;
    }
    Ok(PhysicalMonitorsGuard { monitors })
}

struct TargetDeviceInfo {
    friendly_name: String,
    device_path: String,
    output_technology: DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY,
}

fn query_active_display_paths() -> (Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>) {
    let mut path_count = 0u32;
    let mut mode_count = 0u32;
    let status = unsafe {
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
    };
    if status.0 != 0 || path_count == 0 {
        return (Vec::new(), Vec::new());
    }

    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
    let status = unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
    };
    if status.0 != 0 {
        return (Vec::new(), Vec::new());
    }
    paths.truncate(path_count as usize);
    modes.truncate(mode_count as usize);
    (paths, modes)
}

const DISPLAYCONFIG_PATH_MODE_IDX_INVALID: u32 = 0xFFFF_FFFF;

fn source_position_for_path(
    path: &DISPLAYCONFIG_PATH_INFO,
    modes: &[DISPLAYCONFIG_MODE_INFO],
) -> Option<(i32, i32)> {
    let mode_idx = unsafe { path.sourceInfo.Anonymous.modeInfoIdx };
    if mode_idx == DISPLAYCONFIG_PATH_MODE_IDX_INVALID {
        return None;
    }
    let mode = modes.get(mode_idx as usize)?;
    if mode.infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
        return None;
    }
    let pos = unsafe { mode.Anonymous.sourceMode.position };
    Some((pos.x, pos.y))
}

fn get_source_device_name(path: &DISPLAYCONFIG_PATH_INFO) -> Option<String> {
    let mut req = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: path.sourceInfo.adapterId,
            id: path.sourceInfo.id,
        },
        viewGdiDeviceName: [0u16; 32],
    };
    let res = unsafe { DisplayConfigGetDeviceInfo(&mut req.header) };
    if res != 0 {
        return None;
    }
    Some(utf16_slice_to_string(&req.viewGdiDeviceName))
}

fn get_target_device_info(path: &DISPLAYCONFIG_PATH_INFO) -> Option<TargetDeviceInfo> {
    let mut req = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
            adapterId: path.targetInfo.adapterId,
            id: path.targetInfo.id,
        },
        ..Default::default()
    };
    let res = unsafe { DisplayConfigGetDeviceInfo(&mut req.header) };
    if res != 0 {
        return None;
    }
    Some(TargetDeviceInfo {
        friendly_name: utf16_slice_to_string(&req.monitorFriendlyDeviceName),
        device_path: utf16_slice_to_string(&req.monitorDevicePath),
        output_technology: req.outputTechnology,
    })
}

fn query_hdr_active(path: &DISPLAYCONFIG_PATH_INFO) -> bool {
    // Prefer Win11 24H2+ GET_ADVANCED_COLOR_INFO_2 (type 15) which distinguishes
    // true HDR from SDR with Auto Color Management.
    let mut req2 = DisplayConfigGetAdvancedColorInfo2 {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(
                DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO_2,
            ),
            size: size_of::<DisplayConfigGetAdvancedColorInfo2>() as u32,
            adapterId: path.targetInfo.adapterId,
            id: path.targetInfo.id,
        },
        ..Default::default()
    };
    let res2 = unsafe { DisplayConfigGetDeviceInfo(&mut req2.header) };
    if res2 == 0 {
        return req2.active_color_mode == ADVANCED_COLOR_MODE_HDR;
    }

    // Fallback to legacy DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO on older Windows builds.
    let mut req = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
            size: size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32,
            adapterId: path.targetInfo.adapterId,
            id: path.targetInfo.id,
        },
        ..Default::default()
    };
    let res = unsafe { DisplayConfigGetDeviceInfo(&mut req.header) };
    if res != 0 {
        return false;
    }
    // Bit 1 (0x2) is advancedColorEnabled in DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO.
    unsafe { (req.Anonymous.value & 0x2) != 0 }
}

fn query_sdr_white_level_nits(path: &DISPLAYCONFIG_PATH_INFO) -> Option<f32> {
    let mut req = DISPLAYCONFIG_SDR_WHITE_LEVEL {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
            size: size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
            adapterId: path.targetInfo.adapterId,
            id: path.targetInfo.id,
        },
        SDRWhiteLevel: 0,
    };
    let res = unsafe { DisplayConfigGetDeviceInfo(&mut req.header) };
    if res != 0 || req.SDRWhiteLevel == 0 {
        return None;
    }
    // Windows reports SDR white level in units of 80 nits * 1000.
    Some((req.SDRWhiteLevel as f32) * 80.0 / 1000.0)
}

fn is_internal_output(tech: DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY) -> bool {
    tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
        || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
        || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
        || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS
}

fn connector_label(tech: DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY) -> &'static str {
    if is_internal_output(tech) {
        "Internal"
    } else if tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI {
        "HDMI"
    } else if tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EXTERNAL {
        "DP"
    } else if tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DVI {
        "DVI"
    } else if tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HD15 {
        "VGA"
    } else {
        "Unknown"
    }
}

/// Builds a 256-entry RGB gamma ramp scaled by `percent` (clamped to `20..=100%`).
/// At `100%` produces the exact linear identity ramp `i * 257`.
pub(crate) fn build_gamma_ramp(percent: u8) -> [[u16; 256]; 3] {
    let clamped = clamp_software_brightness(i32::from(percent));
    let mut ramp = [[0u16; 256]; 3];
    if clamped == 100 {
        for i in 0..256 {
            let val = (i as u16) * 257;
            ramp[0][i] = val;
            ramp[1][i] = val;
            ramp[2][i] = val;
        }
    } else {
        let scale = f32::from(clamped) / 100.0;
        for i in 0..256 {
            let val = ((i as f32) * 257.0 * scale).round().clamp(0.0, 65535.0) as u16;
            ramp[0][i] = val;
            ramp[1][i] = val;
            ramp[2][i] = val;
        }
    }
    ramp
}

fn apply_gamma_ramp(gdi_name: &str, percent: u8) -> Result<(), BackendError> {
    if gdi_name.is_empty() {
        return Err(BackendError::unsupported(
            "missing GDI device name for gamma ramp",
        ));
    }
    let driver = to_wide_null("DISPLAY");
    let device = to_wide_null(gdi_name);
    let hdc = unsafe {
        CreateDCW(
            PCWSTR(driver.as_ptr()),
            PCWSTR(device.as_ptr()),
            PCWSTR::null(),
            None,
        )
    };
    if hdc.is_invalid() {
        return Err(BackendError::io(format!("CreateDCW failed for {gdi_name}")));
    }

    let ramp = build_gamma_ramp(percent);
    let ok = unsafe { SetDeviceGammaRamp(hdc, ramp.as_ptr() as *const c_void) != 0 };
    unsafe {
        let _ = DeleteDC(hdc);
    }
    if ok {
        Ok(())
    } else {
        Err(BackendError::io(format!(
            "SetDeviceGammaRamp failed for {gdi_name}"
        )))
    }
}

fn enumerate_hmonitors() -> HashMap<String, (HMONITOR, i32, i32)> {
    let mut map: HashMap<String, (HMONITOR, i32, i32)> = HashMap::new();
    unsafe extern "system" fn callback(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        unsafe {
            let map = &mut *(data.0 as *mut HashMap<String, (HMONITOR, i32, i32)>);
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(hmonitor, &mut info.monitorInfo).as_bool() {
                let name = utf16_slice_to_string(&info.szDevice);
                if !name.is_empty() {
                    let rc = info.monitorInfo.rcMonitor;
                    map.insert(name, (hmonitor, rc.left, rc.top));
                }
            }
        }
        BOOL(1)
    }
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(callback),
            LPARAM(&mut map as *mut _ as isize),
        );
    }
    map
}

fn open_lcd_handle() -> Option<HANDLE> {
    let path = to_wide_null(r"\\.\LCD");
    let handle = unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
    }
    .ok()?;
    if handle.is_invalid() {
        return None;
    }
    Some(handle)
}

fn query_lcd_brightness() -> Option<u8> {
    let handle = open_lcd_handle()?;
    let mut supported = [0u8; 256];
    let mut bytes_ret = 0u32;
    let sup_ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_VIDEO_QUERY_SUPPORTED_BRIGHTNESS,
            None,
            0,
            Some(supported.as_mut_ptr() as *mut c_void),
            supported.len() as u32,
            Some(&mut bytes_ret),
            None,
        )
    };
    if sup_ok.is_err() || bytes_ret == 0 {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return None;
    }

    let mut level = DisplayBrightness::default();
    let mut ret = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS,
            None,
            0,
            Some(&mut level as *mut _ as *mut c_void),
            size_of::<DisplayBrightness>() as u32,
            Some(&mut ret),
            None,
        )
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    if ok.is_err() {
        return None;
    }
    let val = if (level.display_policy & 1) != 0 {
        level.ac_brightness
    } else {
        level.dc_brightness
    };
    Some(clamp_percent(i32::from(val)))
}

fn set_lcd_brightness(value: u8) -> Result<(), BackendError> {
    let handle = open_lcd_handle()
        .ok_or_else(|| BackendError::unsupported("internal LCD device unavailable"))?;
    let clamped = clamp_percent(i32::from(value));
    let payload = DisplayBrightness {
        display_policy: 3,
        ac_brightness: clamped,
        dc_brightness: clamped,
    };
    let mut bytes_ret = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS,
            Some(&payload as *const _ as *const c_void),
            size_of::<DisplayBrightness>() as u32,
            None,
            0,
            Some(&mut bytes_ret),
            None,
        )
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    ok.map_err(|e| BackendError::io(format!("IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS: {e}")))
}

fn utf16_slice_to_string(slice: &[u16]) -> String {
    let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..len])
}

#[cfg(test)]
mod tests {
    use super::*;
    use tt_core::InputSource;

    #[test]
    fn transient_ddcci_error_classification_and_bounded_retries() {
        assert!(is_transient_ddcci_error(0xC026_2582));
        assert!(is_transient_ddcci_error(0xC026_2589));
        assert!(is_transient_ddcci_error(0xC026_258A));
        assert!(is_transient_ddcci_error(0xC026_258B));
        assert!(!is_transient_ddcci_error(0));
        assert!(!is_transient_ddcci_error(0xC026_2581));
        assert!(!is_transient_ddcci_error(0xC026_258C));

        // Transient failure recovers on attempt 3 with 2 sleeps.
        let mut attempts = 0usize;
        let mut sleeps = 0usize;
        let res = retry_transient_ddcci_with_sleep(
            || {
                attempts += 1;
                if attempts < 3 {
                    Err(0xC026_2582)
                } else {
                    Ok(42u32)
                }
            },
            |_| sleeps += 1,
        );
        assert_eq!(res, Ok(42));
        assert_eq!(attempts, 3);
        assert_eq!(sleeps, 2);

        // Non-transient error stops immediately without sleeping or retrying.
        let mut non_transient_attempts = 0usize;
        let mut non_transient_sleeps = 0usize;
        let res2 = retry_transient_ddcci_with_sleep(
            || {
                non_transient_attempts += 1;
                Err::<u32, u32>(0x8007_0005)
            },
            |_| non_transient_sleeps += 1,
        );
        assert_eq!(res2, Err(false));
        assert_eq!(non_transient_attempts, 1);
        assert_eq!(non_transient_sleeps, 0);
    }

    #[test]
    fn brightness_transport_uses_cache_falls_back_and_records_unsupported() {
        // Cached fallback VCP code runs only 1 probe call on cache hit.
        let mut features = BTreeMap::new();
        let mut hl_calls = 0usize;
        let mut vcp_calls = Vec::new();
        let hit = probe_brightness_transport(
            None,
            Some(BrightnessProbeState::Vcp(0x13)),
            &mut features,
            || {
                hl_calls += 1;
                Some((0, 50, 100))
            },
            |code| {
                vcp_calls.push(code);
                (code == 0x13).then_some((60, 100))
            },
        )
        .expect("cached VCP hit");
        assert_eq!(hl_calls, 0);
        assert_eq!(vcp_calls, vec![0x13]);
        assert_eq!(hit.state, BrightnessProbeState::Vcp(0x13));
        assert_eq!(hit.brightness, 60);

        // If cached transport fails, falls back to waterfall without double-calling cached code.
        let mut features2 = BTreeMap::new();
        let mut vcp_calls2 = Vec::new();
        let hit2 = probe_brightness_transport(
            None,
            Some(BrightnessProbeState::Vcp(0x13)),
            &mut features2,
            || None,
            |code| {
                vcp_calls2.push(code);
                (code == 0x6B).then_some((75, 100))
            },
        )
        .expect("fallback VCP hit");
        assert_eq!(vcp_calls2, vec![0x13, 0x10, 0x6B]);
        assert_eq!(hit2.state, BrightnessProbeState::Vcp(0x6B));

        // All 5 probes failing returns None (caller caches Unsupported).
        let mut features3 = BTreeMap::new();
        let total_calls = std::cell::Cell::new(0usize);
        let none = probe_brightness_transport(
            None,
            None,
            &mut features3,
            || {
                total_calls.set(total_calls.get() + 1);
                None
            },
            |_| {
                total_calls.set(total_calls.get() + 1);
                None
            },
        );
        assert!(none.is_none());
        assert_eq!(total_calls.get(), 5);
    }

    #[test]
    fn probe_secondary_vcp_controls_cached_refresh_and_transient_preservation() {
        let mut caps = StaticCapabilities {
            supports_contrast: true,
            contrast_min: 0,
            contrast_max: 100,
            supports_volume: true,
            volume_max: 100,
            supports_mute: true,
            supports_power: true,
            supports_input: true,
            inputs: vec![InputSource::new(0x0F, "DisplayPort-1")],
            discovery_complete: true,
        };
        let mut live = LiveControlState {
            contrast: 40,
            volume: 30,
            muted: true,
            power_on: false,
            current_input: Some(0x0F),
            features: BTreeMap::new(),
        };

        let order = std::cell::RefCell::new(Vec::new());
        probe_secondary_vcp_controls(
            SecondaryProbeTarget::Cached(SecondaryFeatureFilter::ALL),
            &mut caps,
            &mut live,
            || {
                order.borrow_mut().push(VCP_CONTRAST);
                Some((10, 60, 110))
            },
            |code| {
                order.borrow_mut().push(code);
                match code {
                    VCP_VOLUME => Some((50, 100)),
                    VCP_MUTE => None, // transient failure preserves prior live.muted = true
                    VCP_POWER_MODE => Some((1, 4)),
                    VCP_INPUT_SOURCE => Some((0x11, 0x20)),
                    _ => None,
                }
            },
        );

        assert_eq!(
            order.into_inner(),
            vec![
                VCP_CONTRAST,
                VCP_VOLUME,
                VCP_MUTE,
                VCP_POWER_MODE,
                VCP_INPUT_SOURCE
            ]
        );
        assert_eq!(caps.contrast_min, 10);
        assert_eq!(caps.contrast_max, 110);
        assert_eq!(live.contrast, 50);
        assert_eq!(live.volume, 50);
        assert!(
            live.muted,
            "transient mute read failure must retain prior value"
        );
        assert!(live.power_on);
        assert_eq!(live.features.get(&VCP_POWER_MODE), Some(&(1, 5)));
        assert_eq!(live.current_input, Some(0x11));
        assert_eq!(live.features.get(&VCP_INPUT_SOURCE), Some(&(0x11, 0xFF)));
    }

    #[test]
    fn probe_secondary_vcp_controls_discovery_gating_parsed_vs_fallback_inputs_and_zero_vol_max() {
        // Gated discovery with parsed inputs where VCP 0x60 live read returns None:
        // supports_input must still be true and parsed inputs retained.
        let parsed = parse_capabilities("(prot(monitor)vcp(10 12 60(0F 11) 62))");
        let mut caps = StaticCapabilities::default();
        let mut live = LiveControlState::default();
        let probed = std::cell::RefCell::new(Vec::new());
        probe_secondary_vcp_controls(
            SecondaryProbeTarget::Discover(&parsed),
            &mut caps,
            &mut live,
            || {
                probed.borrow_mut().push(VCP_CONTRAST);
                Some((0, 70, 100))
            },
            |code| {
                probed.borrow_mut().push(code);
                match code {
                    VCP_VOLUME => Some((0, 0)), // eff_max == 0 (get_volume_maximum returns 100 for 0/0; test explicit check)
                    VCP_INPUT_SOURCE => None,
                    _ => Some((1, 2)),
                }
            },
        );
        assert_eq!(
            probed.into_inner(),
            vec![VCP_CONTRAST, VCP_VOLUME, VCP_INPUT_SOURCE]
        );
        assert!(caps.supports_contrast);
        assert!(!caps.supports_mute);
        assert!(!caps.supports_power);
        assert!(caps.supports_input);
        assert_eq!(caps.inputs.len(), 2);
        assert_eq!(live.current_input, None);

        // Ungated discovery without parsed inputs uses fallback_input_sources on live 0x60 hit.
        let empty_parsed = ParsedCapabilities::default();
        let mut caps2 = StaticCapabilities::default();
        let mut live2 = LiveControlState::default();
        probe_secondary_vcp_controls(
            SecondaryProbeTarget::Discover(&empty_parsed),
            &mut caps2,
            &mut live2,
            || None,
            |code| match code {
                VCP_MUTE => Some((1, 1)),
                VCP_INPUT_SOURCE => Some((0x1B, 0xFF)),
                _ => None,
            },
        );
        assert!(caps2.supports_mute);
        assert!(live2.muted);
        assert_eq!(live2.features.get(&VCP_MUTE), Some(&(1, 2)));
        assert!(caps2.supports_input);
        assert!(!caps2.inputs.is_empty());
        assert_eq!(live2.current_input, Some(0x1B));
    }

    #[test]
    fn probe_secondary_vcp_controls_cached_refresh_respects_enabled_feature_filter() {
        let mut caps = StaticCapabilities {
            supports_contrast: true,
            contrast_min: 0,
            contrast_max: 100,
            supports_volume: true,
            volume_max: 100,
            supports_mute: true,
            supports_power: true,
            supports_input: true,
            inputs: vec![InputSource::new(0x0F, "DisplayPort-1")],
            discovery_complete: true,
        };
        let mut live = LiveControlState {
            contrast: 40,
            volume: 30,
            muted: false,
            power_on: true,
            current_input: Some(0x0F),
            features: BTreeMap::new(),
        };
        let filter = SecondaryFeatureFilter {
            contrast: true,
            volume: false,
            input: true,
            power: false,
        };
        let probed = std::cell::RefCell::new(Vec::new());
        probe_secondary_vcp_controls(
            SecondaryProbeTarget::Cached(filter),
            &mut caps,
            &mut live,
            || {
                probed.borrow_mut().push(VCP_CONTRAST);
                Some((0, 75, 100))
            },
            |code| {
                probed.borrow_mut().push(code);
                match code {
                    VCP_INPUT_SOURCE => Some((0x11, 0xFF)),
                    _ => Some((99, 100)),
                }
            },
        );
        assert_eq!(probed.into_inner(), vec![VCP_CONTRAST, VCP_INPUT_SOURCE]);
        assert_eq!(live.contrast, 75);
        assert_eq!(live.volume, 30); // untouched because volume disabled
        assert_eq!(live.current_input, Some(0x11));
    }
}
