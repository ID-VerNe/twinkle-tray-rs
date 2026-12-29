//! Real Windows monitor backend using DisplayConfig, DXVA2 DDC/CI, and `\\.\LCD` IOCTLs.

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};

use tt_core::{
    clamp_percent, default_sentinel_path, percent_to_raw, raw_to_percent_range, DdcSentinel,
    MonitorInfo, MonitorType,
};

use windows::core::PCWSTR;
use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes,
    GetMonitorBrightness, GetMonitorContrast, GetNumberOfPhysicalMonitorsFromHMONITOR,
    GetPhysicalMonitorsFromHMONITOR, GetVCPFeatureAndVCPFeatureReply, QueryDisplayConfig,
    SetMonitorBrightness, SetMonitorContrast, SetVCPFeature, DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME,
    DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY, PHYSICAL_MONITOR, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::{CloseHandle, BOOL, HANDLE, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;

use crate::backend::{parse_device_path, BackendError, MonitorBackend};

/// VCP brightness code preference order matching Twinkle Tray's `determineBrightnessVCPCode`.
const VCP_BRIGHTNESS_CANDIDATES: [u8; 4] = [0x10, 0x13, 0x6B, 0x12];
const VCP_CONTRAST: u8 = 0x12;

/// Standard Windows display brightness IOCTLs for `\\.\LCD`.
const IOCTL_VIDEO_QUERY_SUPPORTED_BRIGHTNESS: u32 = 0x0023_0494;
const IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS: u32 = 0x0023_0498;
const IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS: u32 = 0x0023_049C;

/// `DISPLAY_BRIGHTNESS` struct layout expected by `IOCTL_VIDEO_{QUERY,SET}_DISPLAY_BRIGHTNESS`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct DisplayBrightness {
    display_policy: u8,
    ac_brightness: u8,
    dc_brightness: u8,
}

/// Internal tracking info for an enumerated Windows monitor.
#[derive(Debug, Clone)]
struct MonitorTarget {
    gdi_name: String,
    info: MonitorInfo,
    /// Preferred VCP code when using low-level DDC/CI instead of high-level `GetMonitorBrightness`.
    vcp_code: Option<u8>,
    /// True if high-level `GetMonitorBrightness`/`SetMonitorBrightness` succeeded during enumeration.
    use_high_level_ddc: bool,
    /// True if this monitor is backed by `\\.\LCD` IOCTLs.
    use_lcd_ioctl: bool,
}

/// Real Windows monitor control backend.
pub struct WindowsBackend {
    sentinel: DdcSentinel,
    targets: Vec<MonitorTarget>,
}

impl WindowsBackend {
    pub fn new() -> Self {
        Self {
            sentinel: DdcSentinel::new(default_sentinel_path()),
            targets: Vec::new(),
        }
    }

    pub fn check_previous_sentinel(&self) -> Option<tt_core::SentinelState> {
        self.sentinel.was_previous_run_unstable()
    }

    fn find_target_mut(&mut self, id: &str) -> Option<&mut MonitorTarget> {
        self.targets
            .iter_mut()
            .find(|t| t.info.id == id || t.info.key == id)
    }

    fn set_ddc_brightness(
        &self,
        target: &MonitorTarget,
        clamped: u8,
    ) -> Result<(u8, u32), BackendError> {
        let hmonitors = enumerate_hmonitors();
        let hmonitor = hmonitors
            .get(&target.gdi_name)
            .copied()
            .ok_or_else(|| BackendError::not_found(&target.info.id))?;

        let raw = percent_to_raw(clamped, target.info.brightness_min, target.info.effective_max());
        let _guard = self.sentinel.guard(&target.info.id, "set_brightness");

        let phys = get_physical_monitors(hmonitor)?;
        if phys.monitors.is_empty() {
            return Err(BackendError::unsupported("no physical monitor handle"));
        }
        let handle = phys.monitors[0].hPhysicalMonitor;

        let ok = if target.use_high_level_ddc {
            unsafe { SetMonitorBrightness(handle, raw) != 0 }
        } else {
            let code = target.vcp_code.unwrap_or(0x10);
            unsafe { SetVCPFeature(handle, code, raw) != 0 }
        };

        if ok {
            Ok((clamped, raw))
        } else {
            Err(BackendError::io(format!(
                "DDC/CI SetBrightness failed for {}",
                target.info.name
            )))
        }
    }

    fn set_ddc_contrast(
        &self,
        target: &MonitorTarget,
        clamped: u8,
    ) -> Result<(u8, u32), BackendError> {
        let hmonitors = enumerate_hmonitors();
        let hmonitor = hmonitors
            .get(&target.gdi_name)
            .copied()
            .ok_or_else(|| BackendError::not_found(&target.info.id))?;

        let raw = percent_to_raw(clamped, 0, 100);
        let _guard = self.sentinel.guard(&target.info.id, "set_contrast");

        let phys = get_physical_monitors(hmonitor)?;
        if phys.monitors.is_empty() {
            return Err(BackendError::unsupported("no physical monitor handle"));
        }
        let handle = phys.monitors[0].hPhysicalMonitor;

        let hl_ok = unsafe { SetMonitorContrast(handle, raw) != 0 };
        if hl_ok {
            return Ok((clamped, raw));
        }
        let vcp_ok = unsafe { SetVCPFeature(handle, VCP_CONTRAST, raw) != 0 };
        if vcp_ok {
            Ok((clamped, raw))
        } else {
            Err(BackendError::io(format!(
                "DDC/CI SetContrast failed for {}",
                target.info.name
            )))
        }
    }
}

impl Default for WindowsBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MonitorBackend for WindowsBackend {
    fn enumerate(&mut self, include_capabilities: bool) -> Vec<MonitorInfo> {
        let hmonitors = enumerate_hmonitors();
        let paths = query_active_display_paths();
        let lcd_brightness = query_lcd_brightness();

        let mut targets = Vec::with_capacity(paths.len());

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
            let is_internal = target_info
                .as_ref()
                .map(|t| is_internal_output(t.output_technology))
                .unwrap_or(false);
            let is_hdr = query_hdr_active(&path);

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

            let mut info = MonitorInfo {
                id,
                key,
                hwid,
                name,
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
                sdr_white_level_nits: None,
                is_internal,
                disabled: false,
            };

            let mut vcp_code = None;
            let mut use_high_level_ddc = false;
            let mut use_lcd_ioctl = false;

            if is_internal {
                if let Some(level) = lcd_brightness {
                    info.brightness = level;
                    info.brightness_raw = u32::from(level);
                    info.brightness_min = 0;
                    info.brightness_max = 100;
                    info.monitor_type = MonitorType::Wmi;
                    use_lcd_ioctl = true;
                }
            }

            if !use_lcd_ioctl {
                if let Some(&hmonitor) = hmonitors.get(&gdi_name) {
                    let probe = probe_ddc_monitor(
                        &self.sentinel,
                        &info.id,
                        hmonitor,
                        include_capabilities,
                    );
                    if let Some(ddc) = probe {
                        info.brightness = ddc.brightness;
                        info.brightness_raw = ddc.raw;
                        info.brightness_min = ddc.min;
                        info.brightness_max = ddc.max;
                        info.supports_contrast = ddc.supports_contrast;
                        info.contrast = ddc.contrast;
                        info.monitor_type = if is_hdr {
                            MonitorType::Hdr
                        } else {
                            MonitorType::DdcCi
                        };
                        vcp_code = ddc.vcp_code;
                        use_high_level_ddc = ddc.use_high_level;
                    } else if is_hdr {
                        info.monitor_type = MonitorType::Hdr;
                    } else if !is_internal {
                        info.disabled = true;
                    }
                } else if !is_internal {
                    info.disabled = true;
                }
            }

            info.clamp_percentages();
            targets.push(MonitorTarget {
                gdi_name,
                info,
                vcp_code,
                use_high_level_ddc,
                use_lcd_ioctl,
            });
        }

        self.targets = targets;
        self.targets.iter().map(|t| t.info.clone()).collect()
    }

    fn set_brightness(&mut self, id: &str, value: u8) -> Result<(u8, u32), BackendError> {
        let clamped = clamp_percent(i32::from(value));
        let target = self
            .targets
            .iter()
            .find(|t| t.info.id == id || t.info.key == id)
            .cloned()
            .ok_or_else(|| BackendError::not_found(id))?;

        let (applied, raw) = if target.use_lcd_ioctl {
            set_lcd_brightness(clamped)?;
            (clamped, u32::from(clamped))
        } else {
            self.set_ddc_brightness(&target, clamped)?
        };

        if let Some(t) = self.find_target_mut(id) {
            t.info.brightness = applied;
            t.info.brightness_raw = raw;
        }
        Ok((applied, raw))
    }

    fn set_contrast(&mut self, id: &str, value: u8) -> Result<(u8, u32), BackendError> {
        let clamped = clamp_percent(i32::from(value));
        let target = self
            .targets
            .iter()
            .find(|t| t.info.id == id || t.info.key == id)
            .cloned()
            .ok_or_else(|| BackendError::not_found(id))?;

        if !target.info.supports_contrast {
            return Err(BackendError::unsupported(format!(
                "monitor {} does not support contrast control",
                target.info.name
            )));
        }

        let (applied, raw) = self.set_ddc_contrast(&target, clamped)?;
        if let Some(t) = self.find_target_mut(id) {
            t.info.contrast = applied;
        }
        Ok((applied, raw))
    }
}

struct DdcProbeResult {
    brightness: u8,
    raw: u32,
    min: u32,
    max: u32,
    use_high_level: bool,
    vcp_code: Option<u8>,
    supports_contrast: bool,
    contrast: u8,
}

fn probe_ddc_monitor(
    sentinel: &DdcSentinel,
    monitor_id: &str,
    hmonitor: HMONITOR,
    include_capabilities: bool,
) -> Option<DdcProbeResult> {
    let _guard = sentinel.guard(monitor_id, "probe_ddc");
    let phys = get_physical_monitors(hmonitor).ok()?;
    let handle = phys.monitors.first()?.hPhysicalMonitor;

    // 1. Try high-level DXVA2 GetMonitorBrightness first.
    let mut min_b = 0u32;
    let mut cur_b = 0u32;
    let mut max_b = 0u32;
    let hl_ok =
        unsafe { GetMonitorBrightness(handle, &mut min_b, &mut cur_b, &mut max_b) != 0 };

    let (brightness, raw, min, max, use_high_level, vcp_code) = if hl_ok && max_b > 0 {
        let pct = raw_to_percent_range(cur_b, min_b, max_b);
        (pct, cur_b, min_b, max_b, true, None)
    } else {
        // 2. Fallback to low-level VCP feature scan in Twinkle Tray's priority order.
        let mut found = None;
        for code in VCP_BRIGHTNESS_CANDIDATES {
            let mut cur = 0u32;
            let mut max = 0u32;
            let ok = unsafe {
                GetVCPFeatureAndVCPFeatureReply(handle, code, None, &mut cur, Some(&mut max)) != 0
            };
            if ok && max > 0 {
                let pct = raw_to_percent_range(cur, 0, max);
                found = Some((pct, cur, 0, max, false, Some(code)));
                break;
            }
        }
        found?
    };

    let (supports_contrast, contrast) = if include_capabilities {
        let mut min_c = 0u32;
        let mut cur_c = 0u32;
        let mut max_c = 0u32;
        let hl_c = unsafe { GetMonitorContrast(handle, &mut min_c, &mut cur_c, &mut max_c) != 0 };
        if hl_c && max_c > 0 {
            (true, raw_to_percent_range(cur_c, min_c, max_c))
        } else {
            let mut cur = 0u32;
            let mut max = 0u32;
            let ok = unsafe {
                GetVCPFeatureAndVCPFeatureReply(handle, VCP_CONTRAST, None, &mut cur, Some(&mut max))
                    != 0
            };
            if ok && max > 0 {
                (true, raw_to_percent_range(cur, 0, max))
            } else {
                (false, 50)
            }
        }
    } else {
        (false, 50)
    };

    Some(DdcProbeResult {
        brightness,
        raw,
        min,
        max,
        use_high_level,
        vcp_code,
        supports_contrast,
        contrast,
    })
}

/// RAII wrapper ensuring `DestroyPhysicalMonitors` is always called.
struct PhysicalMonitorsGuard {
    monitors: Vec<PHYSICAL_MONITOR>,
}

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
        GetNumberOfPhysicalMonitorsFromHMONITOR(hmonitor, &mut count)
            .map_err(|e| BackendError::io(format!("GetNumberOfPhysicalMonitorsFromHMONITOR: {e}")))?;
    }
    if count == 0 {
        return Ok(PhysicalMonitorsGuard {
            monitors: Vec::new(),
        });
    }
    let mut monitors: Vec<PHYSICAL_MONITOR> = vec![unsafe { zeroed() }; count as usize];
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

fn query_active_display_paths() -> Vec<DISPLAYCONFIG_PATH_INFO> {
    let mut path_count = 0u32;
    let mut mode_count = 0u32;
    let status = unsafe {
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
    };
    if status.0 != 0 || path_count == 0 {
        return Vec::new();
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
        return Vec::new();
    }
    paths.truncate(path_count as usize);
    paths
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

fn is_internal_output(tech: DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY) -> bool {
    tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
        || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
        || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
        || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS
}

fn enumerate_hmonitors() -> HashMap<String, HMONITOR> {
    let mut map: HashMap<String, HMONITOR> = HashMap::new();
    unsafe extern "system" fn callback(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let map = &mut *(data.0 as *mut HashMap<String, HMONITOR>);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmonitor, &mut info.monitorInfo).as_bool() {
            let name = utf16_slice_to_string(&info.szDevice);
            if !name.is_empty() {
                map.insert(name, hmonitor);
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
    let mut path: Vec<u16> = r"\\.\LCD".encode_utf16().chain(std::iter::once(0)).collect();
    let handle = unsafe {
        CreateFileW(
            PCWSTR(path.as_mut_ptr()),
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
    // Policy 1 = AC, 2 = DC, 3 = Both. Return AC if active else DC.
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
        display_policy: 3, // apply to both AC and DC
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
