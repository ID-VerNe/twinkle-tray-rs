use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MonitorType {
    #[default]
    DdcCi,
    Wmi,
    Hdr,
    Simulated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct InputSource {
    pub code: u16,
    pub label: String,
}

impl InputSource {
    pub fn new(code: u16, label: impl Into<String>) -> Self {
        Self {
            code,
            label: label.into(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_volume_max() -> u32 {
    100
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MonitorInfo {
    pub id: String,
    pub key: String,
    pub hwid: Vec<String>,
    pub name: String,
    pub serial: String,
    pub connector: String,
    pub brightness: u8,
    pub brightness_raw: u32,
    pub brightness_min: u32,
    pub brightness_max: u32,
    pub brightness_vcp_code: Option<u8>,
    pub monitor_type: MonitorType,
    pub supports_contrast: bool,
    pub contrast: u8,
    pub supports_volume: bool,
    pub volume: u8,
    #[serde(default = "default_volume_max")]
    pub volume_max: u32,
    pub muted: bool,
    pub supports_mute: bool,
    pub supports_power: bool,
    #[serde(default = "default_true")]
    pub power_on: bool,
    pub supports_input: bool,
    pub current_input: Option<u16>,
    pub inputs: Vec<InputSource>,
    pub is_hdr: bool,
    pub sdr_white_level_nits: Option<f32>,
    pub gamma_brightness: Option<u8>,
    pub is_internal: bool,
    pub disabled: bool,
    pub ddc_quarantined: bool,
    pub position_x: Option<i32>,
    pub position_y: Option<i32>,
    pub gdi_device_name: Option<String>,
    pub features: BTreeMap<u8, (u32, u32)>,
}

impl Default for MonitorInfo {
    fn default() -> Self {
        Self {
            id: String::new(),
            key: String::new(),
            hwid: Vec::new(),
            name: String::new(),
            serial: String::new(),
            connector: "Unknown".to_string(),
            brightness: 50,
            brightness_raw: 50,
            brightness_min: 0,
            brightness_max: 100,
            brightness_vcp_code: None,
            monitor_type: MonitorType::DdcCi,
            supports_contrast: false,
            contrast: 50,
            supports_volume: false,
            volume: 0,
            volume_max: 100,
            muted: false,
            supports_mute: false,
            supports_power: false,
            power_on: true,
            supports_input: false,
            current_input: None,
            inputs: Vec::new(),
            is_hdr: false,
            sdr_white_level_nits: None,
            gamma_brightness: None,
            is_internal: false,
            disabled: false,
            ddc_quarantined: false,
            position_x: None,
            position_y: None,
            gdi_device_name: None,
            features: BTreeMap::new(),
        }
    }
}

impl MonitorInfo {
    /// Returns the effective maximum raw value (defaults to 100 when reported max is 0).
    pub fn effective_max(&self) -> u32 {
        if self.brightness_max == 0 {
            100
        } else {
            self.brightness_max
        }
    }

    /// Clamps percentage fields (`brightness`, `contrast`, `volume`) to `0..=100`.
    pub fn clamp_percentages(&mut self) {
        self.brightness = self.brightness.min(100);
        self.contrast = self.contrast.min(100);
        self.volume = self.volume.min(100);
    }

    /// Returns deterministic mock monitors for UI development and headless verification.
    pub fn mock_monitors() -> Vec<Self> {
        let mut dell_features = BTreeMap::new();
        dell_features.insert(0x10, (72, 100));
        dell_features.insert(0x12, (68, 100));
        dell_features.insert(0x60, (0x0F, 0xFF));
        dell_features.insert(0x62, (42, 100));
        dell_features.insert(0x8D, (2, 2));
        dell_features.insert(0xD6, (1, 5));

        vec![
            Self {
                id: "DISPLAY\\DELA1C2\\4&1a2b3c4d&0&UID12345".to_string(),
                key: "DELA1C2_UID12345".to_string(),
                hwid: vec![
                    "DISPLAY".to_string(),
                    "DELA1C2".to_string(),
                    "4&1a2b3c4d&0&UID12345".to_string(),
                ],
                name: "Dell U2723QE".to_string(),
                serial: "DL-U2723QE-001".to_string(),
                connector: "DP".to_string(),
                brightness: 72,
                brightness_raw: 72,
                brightness_min: 0,
                brightness_max: 100,
                brightness_vcp_code: Some(0x10),
                monitor_type: MonitorType::DdcCi,
                supports_contrast: true,
                contrast: 68,
                supports_volume: true,
                volume: 42,
                volume_max: 100,
                muted: false,
                supports_mute: true,
                supports_power: true,
                power_on: true,
                supports_input: true,
                current_input: Some(0x0F),
                inputs: vec![
                    InputSource::new(0x11, "HDMI 1"),
                    InputSource::new(0x12, "HDMI 2"),
                    InputSource::new(0x0F, "DP"),
                    InputSource::new(0x1B, "USB-C"),
                ],
                is_hdr: false,
                sdr_white_level_nits: None,
                gamma_brightness: None,
                is_internal: false,
                disabled: false,
                ddc_quarantined: false,
                position_x: Some(0),
                position_y: Some(0),
                gdi_device_name: Some("\\\\.\\DISPLAY1".to_string()),
                features: dell_features,
            },
            Self {
                id: "DISPLAY\\BOE0925\\4&5e6f7a8b&0&UID8388688".to_string(),
                key: "BOE0925_INTERNAL".to_string(),
                hwid: vec![
                    "DISPLAY".to_string(),
                    "BOE0925".to_string(),
                    "4&5e6f7a8b&0&UID8388688".to_string(),
                ],
                name: "Built-in Display".to_string(),
                serial: "BOE-INTERNAL-001".to_string(),
                connector: "Internal".to_string(),
                brightness: 55,
                brightness_raw: 55,
                brightness_min: 0,
                brightness_max: 100,
                brightness_vcp_code: None,
                monitor_type: MonitorType::Wmi,
                supports_contrast: false,
                contrast: 50,
                supports_volume: false,
                volume: 0,
                volume_max: 100,
                muted: false,
                supports_mute: false,
                supports_power: false,
                power_on: true,
                supports_input: false,
                current_input: None,
                inputs: Vec::new(),
                is_hdr: false,
                sdr_white_level_nits: None,
                gamma_brightness: None,
                is_internal: true,
                disabled: false,
                ddc_quarantined: false,
                position_x: Some(1920),
                position_y: Some(0),
                gdi_device_name: Some("\\\\.\\DISPLAY2".to_string()),
                features: BTreeMap::new(),
            },
        ]
    }
}

/// Sorts `monitors` in place by their Windows desktop coordinates `(position_x, position_y)`
/// ascending as signed `i32` values (left-to-right, then top-to-bottom).
///
/// Monitors without both coordinates are placed after positioned monitors in their original
/// enumeration order, and mirrored displays with identical `(x, y)` coordinates break ties
/// deterministically by preserving original enumeration order.
pub fn sort_monitors_by_spatial_position(monitors: &mut [MonitorInfo]) {
    if monitors.len() <= 1 {
        return;
    }
    monitors.sort_by_key(|m| match (m.position_x, m.position_y) {
        (Some(x), Some(y)) => (0u8, x, y),
        _ => (1u8, i32::MAX, i32::MAX),
    });
}

/// Orders `monitors` in place using spatial coordinates when `sort_by_windows_layout` is
/// enabled, or falls back to `display_order` when disabled.
pub fn sort_monitors_for_settings(
    monitors: &mut [MonitorInfo],
    sort_by_windows_layout: bool,
    display_order: &[String],
) {
    if sort_by_windows_layout {
        sort_monitors_by_spatial_position(monitors);
    } else {
        sort_monitors_by_display_order(monitors, display_order);
    }
}

/// Moves the monitor at index `from` to target index `to` in `monitors`.
///
/// Returns `true` if the order changed.
pub fn move_monitor_to_index(monitors: &mut Vec<MonitorInfo>, from: usize, to: usize) -> bool {
    if from >= monitors.len() || to >= monitors.len() || from == to {
        return false;
    }
    let item = monitors.remove(from);
    monitors.insert(to, item);
    true
}

/// Converts a drag-and-drop insertion slot (`0..=len`) into the final target index
/// for moving item `from`, returning `None` when dropping onto the same position.
pub fn drag_slot_to_target_index(len: usize, from: usize, insert_slot: usize) -> Option<usize> {
    if from >= len || len <= 1 {
        return None;
    }
    let clamped_slot = insert_slot.min(len);
    let target = if clamped_slot > from {
        clamped_slot - 1
    } else {
        clamped_slot
    };
    if target == from || target >= len {
        None
    } else {
        Some(target)
    }
}

/// Orders `monitors` in place according to `display_order`.
///
/// Each monitor is matched by `MonitorInfo.key` first (when non-empty), with
/// `MonitorInfo.id` used as a fallback. Monitors not present in `display_order`
/// are appended at the end in their original worker order. Duplicate keys in
/// `display_order` resolve to their earliest position, and ties preserve
/// original order.
pub fn sort_monitors_by_display_order(monitors: &mut [MonitorInfo], display_order: &[String]) {
    if display_order.is_empty() || monitors.len() <= 1 {
        return;
    }

    monitors.sort_by_key(|m| {
        if !m.key.is_empty()
            && let Some(pos) = display_order.iter().position(|entry| entry == &m.key)
        {
            return pos;
        }
        if !m.id.is_empty()
            && let Some(pos) = display_order.iter().position(|entry| entry == &m.id)
        {
            return pos;
        }
        usize::MAX
    });
}

/// Updates `display_order` after reordering `connected_monitors` while preserving
/// saved entries for temporarily disconnected monitors in their relative slots.
pub fn update_display_order_preserving_disconnected(
    existing_order: &[String],
    connected_monitors: &[MonitorInfo],
) -> Vec<String> {
    use std::collections::HashSet;

    let canonical_key = |m: &MonitorInfo| -> String {
        if !m.key.is_empty() {
            m.key.clone()
        } else {
            m.id.clone()
        }
    };

    let mut connected_keys = connected_monitors.iter().map(canonical_key);
    let mut seen_connected: HashSet<usize> = HashSet::new();
    let mut seen_disconnected: HashSet<&str> = HashSet::new();
    let mut result = Vec::with_capacity(existing_order.len().max(connected_monitors.len()));

    for entry in existing_order {
        if entry.is_empty() {
            continue;
        }
        let matched_connected = connected_monitors
            .iter()
            .position(|m| !m.key.is_empty() && m.key == *entry)
            .or_else(|| {
                connected_monitors
                    .iter()
                    .position(|m| !m.id.is_empty() && m.id == *entry)
            });

        if let Some(ci) = matched_connected {
            if seen_connected.insert(ci)
                && let Some(next_key) = connected_keys.next()
                && !next_key.is_empty()
            {
                result.push(next_key);
            }
        } else if seen_disconnected.insert(entry.as_str()) {
            result.push(entry.clone());
        }
    }

    for key in connected_keys {
        if !key.is_empty() {
            result.push(key);
        }
    }

    result
}
