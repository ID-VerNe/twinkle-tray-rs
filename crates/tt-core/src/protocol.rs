use crate::monitor::MonitorInfo;
use crate::settings::AppSettings;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

fn default_ddc_power_off_value() -> u8 {
    5
}

fn default_true() -> bool {
    true
}

/// Brightness update channel emitted by `tt-monitor` on `Response::BrightnessUpdated`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrightnessChannel {
    #[default]
    Hardware,
    Sdr,
    Gamma,
}

/// Stateful worker configuration synchronized from `tt-app` to `tt-monitor` over IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkerConfig {
    pub disabled_ddc_displays: Vec<String>,
    pub user_vcp_overrides: BTreeMap<String, u8>,
    #[serde(default = "default_ddc_power_off_value")]
    pub ddc_power_off_value: u8,
    pub hide_closed_lid: bool,
    pub lid_closed: bool,
    #[serde(default = "default_true")]
    pub enable_contrast: bool,
    #[serde(default = "default_true")]
    pub enable_volume: bool,
    #[serde(default = "default_true")]
    pub enable_input_switch: bool,
    #[serde(default = "default_true")]
    pub enable_power: bool,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            disabled_ddc_displays: Vec::new(),
            user_vcp_overrides: BTreeMap::new(),
            ddc_power_off_value: default_ddc_power_off_value(),
            hide_closed_lid: false,
            lid_closed: false,
            enable_contrast: true,
            enable_volume: true,
            enable_input_switch: true,
            enable_power: true,
        }
    }
}

impl WorkerConfig {
    /// Builds a `WorkerConfig` snapshot from `AppSettings` and the current laptop lid state.
    pub fn from_settings(settings: &AppSettings, lid_closed: bool) -> Self {
        Self {
            disabled_ddc_displays: settings.disabled_ddc_displays.clone(),
            user_vcp_overrides: settings.user_vcp_overrides.clone(),
            ddc_power_off_value: settings.ddc_power_off_value,
            hide_closed_lid: settings.hide_closed_lid,
            lid_closed,
            enable_contrast: settings.enable_contrast,
            enable_volume: settings.enable_volume,
            enable_input_switch: settings.enable_input_switch,
            enable_power: settings.enable_power,
        }
    }

    /// Returns the MCCS VCP `0xD6` power-off value clamped to valid values `2..=5` (defaulting to `5`).
    pub fn effective_power_off_value(&self) -> u32 {
        if self.ddc_power_off_value == 0 {
            5
        } else {
            u32::from(self.ddc_power_off_value.clamp(2, 5))
        }
    }

    /// Returns `true` if DDC/CI is explicitly disabled for a monitor matching `id` or `key`.
    pub fn is_ddc_disabled(&self, id: &str, key: &str) -> bool {
        self.disabled_ddc_displays
            .iter()
            .any(|entry| entry == id || entry == key)
    }

    /// Returns any user-configured VCP brightness override code for `id` or `key`.
    pub fn vcp_override(&self, id: &str, key: &str) -> Option<u8> {
        self.user_vcp_overrides
            .get(id)
            .or_else(|| self.user_vcp_overrides.get(key))
            .copied()
    }
}

/// Requests sent from `tt-app` to `tt-monitor` over stdio JSON lines.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    Ping,
    ApplyWorkerConfig(WorkerConfig),
    ClearQuarantine { monitor_id: String },
    Enumerate { include_capabilities: bool },
    SetBrightness { id: String, value: u8 },
    SetContrast { id: String, value: u8 },
    SetVolume { id: String, value: u8 },
    SetMute { id: String, muted: bool },
    SetInput { id: String, code: u16 },
    SetPower { id: String, on: bool },
    SetSdrWhiteLevel { id: String, percent: u8 },
    SetGammaBrightness { id: String, percent: u8 },
    SetVcpFeature { id: String, code: u8, value: u16 },
    GetVcpFeature { id: String, code: u8 },
    RefreshAll,
    Shutdown,
}

/// Responses sent from `tt-monitor` to `tt-app` over stdio JSON lines.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Response {
    Ready,
    Pong,
    Monitors(Vec<MonitorInfo>),
    BrightnessUpdated {
        id: String,
        value: u8,
        raw: u32,
        #[serde(default)]
        channel: BrightnessChannel,
    },
    FeatureUpdated {
        id: String,
        code: u8,
        value: u32,
        max: u32,
    },
    Error {
        code: String,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor_id: Option<String>,
    },
}

/// Asynchronous events emitted by `tt-monitor`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    WorkerWarning { message: String },
}

/// Unified stdout message from `tt-monitor`, decoding both `Response` and `Event` JSON lines
/// while remaining backwards-compatible with existing `Request`/`Response` formats.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum WorkerMessage {
    Response(Response),
    Event(Event),
}

impl<'de> Deserialize<'de> for WorkerMessage {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        if let Ok(resp) = serde_json::from_value::<Response>(value.clone()) {
            return Ok(WorkerMessage::Response(resp));
        }
        serde_json::from_value::<Event>(value)
            .map(WorkerMessage::Event)
            .map_err(serde::de::Error::custom)
    }
}

/// Serializes a protocol message as a compact single JSON line terminated by `\n`.
pub fn encode_json_line<T: Serialize>(msg: &T) -> serde_json::Result<String> {
    let mut line = serde_json::to_string(msg)?;
    line.push('\n');
    Ok(line)
}

/// Deserializes a single JSON line into a protocol message.
pub fn decode_json_line<T: DeserializeOwned>(line: &str) -> serde_json::Result<T> {
    serde_json::from_str(line.trim())
}
