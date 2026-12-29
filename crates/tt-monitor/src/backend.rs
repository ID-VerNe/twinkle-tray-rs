use tt_core::{
    clamp_percent, clamp_software_brightness, get_volume_maximum, percent_to_raw,
    percent_to_sdr_nits, raw_to_percent_range, scale_volume, InputSource, MonitorInfo,
};

/// Error returned by a monitor backend operation.
#[derive(Debug, Clone)]
pub struct BackendError {
    pub code: &'static str,
    pub message: String,
}

impl BackendError {
    pub fn not_found(id: &str) -> Self {
        Self {
            code: "not_found",
            message: format!("monitor not found: {id}"),
        }
    }

    pub fn unsupported(msg: impl Into<String>) -> Self {
        Self {
            code: "unsupported",
            message: msg.into(),
        }
    }

    pub fn io(msg: impl Into<String>) -> Self {
        Self {
            code: "io_error",
            message: msg.into(),
        }
    }
}

/// Abstract monitor control backend implemented by real Windows APIs and mock mode.
pub trait MonitorBackend {
    /// Enumerates all active monitors. When `include_capabilities` is true, probes contrast/VCP/inputs.
    fn enumerate(&mut self, include_capabilities: bool) -> Vec<MonitorInfo>;

    /// Sets brightness percentage (`0..=100`) for `id`, returning `(clamped_percent, raw_value)`.
    fn set_brightness(&mut self, id: &str, value: u8) -> Result<(u8, u32), BackendError>;

    /// Sets contrast percentage (`0..=100`) for `id`, returning `(clamped_percent, raw_value)`.
    fn set_contrast(&mut self, id: &str, value: u8) -> Result<(u8, u32), BackendError>;

    /// Sets audio volume percentage (`0..=100`) via VCP `0x62`.
    fn set_volume(&mut self, id: &str, value: u8) -> Result<(u8, u32, u32), BackendError>;

    /// Sets audio mute state via VCP `0x8D`.
    fn set_mute(&mut self, id: &str, muted: bool) -> Result<u32, BackendError>;

    /// Sets active video input source via VCP `0x60`.
    fn set_input(&mut self, id: &str, code: u16) -> Result<u32, BackendError>;

    /// Sets monitor power mode via VCP `0xD6`.
    fn set_power(&mut self, id: &str, on: bool) -> Result<u32, BackendError>;

    /// Sets HDR SDR white level mapped from `0..=100%` to `80..=480` nits.
    fn set_sdr_white_level(&mut self, id: &str, percent: u8) -> Result<(u8, u32), BackendError>;

    /// Sets software gamma ramp brightness (`20..=100%`).
    fn set_gamma_brightness(&mut self, id: &str, percent: u8) -> Result<(u8, u32), BackendError>;

    /// Reads an arbitrary VCP feature code, returning `(current, max)`.
    fn get_vcp_feature(&mut self, id: &str, code: u8) -> Result<(u32, u32), BackendError>;

    /// Writes an arbitrary VCP feature code.
    fn set_vcp_feature(
        &mut self,
        id: &str,
        code: u8,
        value: u16,
    ) -> Result<(u32, u32), BackendError>;
}

/// Deterministic mock backend for testing UI/IPC without DDC/CI hardware.
pub struct MockBackend {
    monitors: Vec<MonitorInfo>,
}

impl MockBackend {
    pub fn new() -> Self {
        Self {
            monitors: MonitorInfo::mock_monitors(),
        }
    }

    fn find_mut(&mut self, id: &str) -> Result<&mut MonitorInfo, BackendError> {
        self.monitors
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
    fn enumerate(&mut self, _include_capabilities: bool) -> Vec<MonitorInfo> {
        self.monitors.clone()
    }

    fn set_brightness(&mut self, id: &str, value: u8) -> Result<(u8, u32), BackendError> {
        let clamped = clamp_percent(i32::from(value));
        let mon = self.find_mut(id)?;
        let raw = percent_to_raw(clamped, mon.brightness_min, mon.effective_max());
        mon.brightness = clamped;
        mon.brightness_raw = raw;
        if let Some(code) = mon.brightness_vcp_code {
            mon.features.insert(code, (raw, mon.effective_max()));
        }
        Ok((clamped, raw))
    }

    fn set_contrast(&mut self, id: &str, value: u8) -> Result<(u8, u32), BackendError> {
        let clamped = clamp_percent(i32::from(value));
        let mon = self.find_mut(id)?;
        if !mon.supports_contrast {
            return Err(BackendError::unsupported(format!(
                "monitor {} does not support contrast control",
                mon.name
            )));
        }
        let raw = percent_to_raw(clamped, 0, 100);
        mon.contrast = raw_to_percent_range(raw, 0, 100);
        mon.features.insert(0x12, (raw, 100));
        Ok((mon.contrast, raw))
    }

    fn set_volume(&mut self, id: &str, value: u8) -> Result<(u8, u32, u32), BackendError> {
        let clamped = clamp_percent(i32::from(value));
        let mon = self.find_mut(id)?;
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

    fn set_mute(&mut self, id: &str, muted: bool) -> Result<u32, BackendError> {
        let mon = self.find_mut(id)?;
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

    fn set_input(&mut self, id: &str, code: u16) -> Result<u32, BackendError> {
        let mon = self.find_mut(id)?;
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

    fn set_power(&mut self, id: &str, on: bool) -> Result<u32, BackendError> {
        let mon = self.find_mut(id)?;
        if !mon.supports_power {
            return Err(BackendError::unsupported(format!(
                "monitor {} does not support power control",
                mon.name
            )));
        }
        mon.power_on = on;
        let raw = if on { 1 } else { 5 };
        mon.features.insert(0xD6, (raw, 5));
        Ok(raw)
    }

    fn set_sdr_white_level(&mut self, id: &str, percent: u8) -> Result<(u8, u32), BackendError> {
        let clamped = clamp_percent(i32::from(percent));
        let nits = percent_to_sdr_nits(clamped);
        let mon = self.find_mut(id)?;
        mon.sdr_white_level_nits = Some(nits);
        Ok((clamped, nits.round() as u32))
    }

    fn set_gamma_brightness(&mut self, id: &str, percent: u8) -> Result<(u8, u32), BackendError> {
        let clamped = clamp_software_brightness(i32::from(percent));
        let mon = self.find_mut(id)?;
        mon.gamma_brightness = Some(clamped);
        Ok((clamped, u32::from(clamped)))
    }

    fn get_vcp_feature(&mut self, id: &str, code: u8) -> Result<(u32, u32), BackendError> {
        let mon = self.find_mut(id)?;
        let &(cur, max) = mon
            .features
            .get(&code)
            .ok_or_else(|| BackendError::unsupported(format!("VCP 0x{code:02X} not cached")))?;
        Ok((cur, max))
    }

    fn set_vcp_feature(
        &mut self,
        id: &str,
        code: u8,
        value: u16,
    ) -> Result<(u32, u32), BackendError> {
        let mon = self.find_mut(id)?;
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

/// Parses a Windows monitor device path such as
/// `\\?\DISPLAY#DELA1C2#4&1a2b3c4d&0&UID12345#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}`
/// into `(id, key, hwid)`.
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
        _ => format!("0x{code:02X}"),
    }
}

/// Parses `vcp(... 60(0F 11 12 ...) ...)` from a DDC/CI capabilities string.
/// Deduplicates input codes preserving discovery order and ignores invalid tokens.
pub fn parse_input_sources_from_capabilities(caps: &str) -> Vec<InputSource> {
    let bytes = caps.as_bytes();
    let lower = caps.to_ascii_lowercase();
    let Some(vcp_start) = lower.find("vcp(") else {
        return Vec::new();
    };
    let slice = &lower[vcp_start + 4..];

    // Scan top-level tokens inside vcp(...) looking for feature code "60("
    let mut i = 0;
    let sbytes = slice.as_bytes();
    let mut depth = 1usize;
    let mut list_start: Option<usize> = None;

    while i < sbytes.len() && depth > 0 {
        let ch = sbytes[i];
        if ch == b'(' {
            depth += 1;
            i += 1;
        } else if ch == b')' {
            depth -= 1;
            i += 1;
        } else if depth == 1
            && (ch == b'6')
            && i + 2 < sbytes.len()
            && sbytes[i + 1] == b'0'
            && sbytes[i + 2] == b'('
        {
            // Ensure token boundary before "60("
            let prev_ok = i == 0 || sbytes[i - 1].is_ascii_whitespace() || sbytes[i - 1] == b')';
            if prev_ok {
                list_start = Some(i + 3);
                break;
            }
            i += 1;
        } else {
            i += 1;
        }
    }

    let Some(start) = list_start else {
        return Vec::new();
    };
    let rest = &slice[start..];
    let Some(end) = rest.find(')') else {
        return Vec::new();
    };
    let _ = bytes;
    let inner = &rest[..end];

    let mut seen = Vec::new();
    let mut out = Vec::new();
    for tok in inner.split_whitespace() {
        let tok = tok.trim_start_matches("0x");
        if let Ok(code) = u16::from_str_radix(tok, 16) {
            if !seen.contains(&code) {
                seen.push(code);
                out.push(InputSource::new(code, input_code_label(code)));
            }
        }
    }
    out
}
