use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MonitorType {
    #[default]
    DdcCi,
    Wmi,
    Hdr,
    Simulated,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MonitorInfo {
    pub id: String,
    pub key: String,
    pub hwid: Vec<String>,
    pub name: String,
    pub brightness: u8,
    pub brightness_raw: u32,
    pub brightness_min: u32,
    pub brightness_max: u32,
    pub monitor_type: MonitorType,
    pub supports_contrast: bool,
    pub contrast: u8,
    pub is_hdr: bool,
    pub sdr_white_level_nits: Option<f32>,
    pub is_internal: bool,
    pub disabled: bool,
}

impl Default for MonitorInfo {
    fn default() -> Self {
        Self {
            id: String::new(),
            key: String::new(),
            hwid: Vec::new(),
            name: String::new(),
            brightness: 50,
            brightness_raw: 50,
            brightness_min: 0,
            brightness_max: 100,
            monitor_type: MonitorType::DdcCi,
            supports_contrast: false,
            contrast: 50,
            is_hdr: false,
            sdr_white_level_nits: None,
            is_internal: false,
            disabled: false,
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

    /// Clamps brightness and contrast percentages to 0..=100.
    pub fn clamp_percentages(&mut self) {
        self.brightness = self.brightness.min(100);
        self.contrast = self.contrast.min(100);
    }

    /// Returns deterministic mock monitors for UI development and headless verification.
    pub fn mock_monitors() -> Vec<Self> {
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
                brightness: 72,
                brightness_raw: 72,
                brightness_min: 0,
                brightness_max: 100,
                monitor_type: MonitorType::DdcCi,
                supports_contrast: true,
                contrast: 68,
                is_hdr: false,
                sdr_white_level_nits: None,
                is_internal: false,
                disabled: false,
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
                brightness: 55,
                brightness_raw: 55,
                brightness_min: 0,
                brightness_max: 100,
                monitor_type: MonitorType::Wmi,
                supports_contrast: false,
                contrast: 50,
                is_hdr: false,
                sdr_white_level_nits: None,
                is_internal: true,
                disabled: false,
            },
        ]
    }
}
