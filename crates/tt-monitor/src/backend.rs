use tt_core::{clamp_percent, percent_to_raw, raw_to_percent_range, MonitorInfo};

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
    /// Enumerates all active monitors. When `include_capabilities` is true, probes contrast/VCP ranges.
    fn enumerate(&mut self, include_capabilities: bool) -> Vec<MonitorInfo>;

    /// Sets brightness percentage (`0..=100`) for `id`, returning `(clamped_percent, raw_value)`.
    fn set_brightness(&mut self, id: &str, value: u8) -> Result<(u8, u32), BackendError>;

    /// Sets contrast percentage (`0..=100`) for `id`, returning `(clamped_percent, raw_value)`.
    fn set_contrast(&mut self, id: &str, value: u8) -> Result<(u8, u32), BackendError>;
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
        let mon = self
            .monitors
            .iter_mut()
            .find(|m| m.id == id || m.key == id)
            .ok_or_else(|| BackendError::not_found(id))?;
        let raw = percent_to_raw(clamped, mon.brightness_min, mon.effective_max());
        mon.brightness = clamped;
        mon.brightness_raw = raw;
        Ok((clamped, raw))
    }

    fn set_contrast(&mut self, id: &str, value: u8) -> Result<(u8, u32), BackendError> {
        let clamped = clamp_percent(i32::from(value));
        let mon = self
            .monitors
            .iter_mut()
            .find(|m| m.id == id || m.key == id)
            .ok_or_else(|| BackendError::not_found(id))?;
        if !mon.supports_contrast {
            return Err(BackendError::unsupported(format!(
                "monitor {} does not support contrast control",
                mon.name
            )));
        }
        let raw = percent_to_raw(clamped, 0, 100);
        mon.contrast = raw_to_percent_range(raw, 0, 100);
        Ok((mon.contrast, raw))
    }
}

/// Parses a Windows monitor device path such as
/// `\\?\DISPLAY#DELA1C2#4&1a2b3c4d&0&UID12345#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}`
/// into `(id, key, hwid)`.
pub fn parse_device_path(device_path: &str, fallback_index: usize) -> (String, String, Vec<String>) {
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
        let hwid = vec!["DISPLAY".to_string(), "UNKNOWN".to_string(), fallback_index.to_string()];
        (id, key, hwid)
    }
}
