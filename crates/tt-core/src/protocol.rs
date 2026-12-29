use crate::monitor::MonitorInfo;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Requests sent from `tt-app` to `tt-monitor` over stdio JSON lines.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    Ping,
    Enumerate { include_capabilities: bool },
    SetBrightness { id: String, value: u8 },
    SetContrast { id: String, value: u8 },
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
    BrightnessUpdated { id: String, value: u8, raw: u32 },
    Error { code: String, message: String },
}

/// Asynchronous events emitted by `tt-monitor`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    DisplayChanged,
    MonitorUpdated(MonitorInfo),
    WorkerWarning { message: String },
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
