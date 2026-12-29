use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tt_core::ThemeMode;

use crate::PlatformError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", content = "value", rename_all = "snake_case")]
pub enum BrightnessOp {
    Set(i32),
    Offset(i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VcpArg {
    pub code: u8,
    pub value: u16,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliArgs {
    pub monitor_num: Option<u32>,
    pub monitor_id: Option<String>,
    pub all: bool,
    pub brightness: Option<BrightnessOp>,
    pub use_time: bool,
    pub overlay: bool,
    pub panel: bool,
    pub list: bool,
    pub vcp: Option<VcpArg>,
    pub use_udp: bool,
    pub show_on_start: bool,
    pub mock: bool,
    pub theme: Option<ThemeMode>,
    pub expand_contrast: bool,
    pub render_preview: Option<PathBuf>,
    pub preview_tab: Option<String>,
    pub settings: bool,
    pub first_run: bool,
    pub intro: bool,
}

impl CliArgs {
    /// Returns true if any flag represents a runtime action that can be
    /// forwarded to an already-running instance.
    pub fn is_action_command(&self) -> bool {
        self.list
            || self.overlay
            || self.panel
            || self.settings
            || self.use_time
            || self.brightness.is_some()
            || self.vcp.is_some()
    }

    /// Validates combinations matching `src/Utils.js::handleProcessedArgs`.
    pub fn validate_command(&self) -> Result<(), &'static str> {
        if self.panel || self.list || self.settings || self.overlay {
            return Ok(());
        }
        let has_target =
            self.monitor_id.is_some() || self.monitor_num.is_some() || self.all || self.use_time;
        let has_action = self.brightness.is_some() || self.vcp.is_some() || self.use_time;
        if !has_target {
            return Err("Missing monitor argument.");
        }
        if !has_action {
            return Err("Missing brightness argument.");
        }
        Ok(())
    }
}

/// Parses a VCP code/value pair like `"0xD6:5"` or `"214:5"`.
pub fn parse_vcp_arg(raw: &str) -> Option<VcpArg> {
    let trimmed = raw.trim().trim_matches('"');
    let (code_str, val_str) = trimmed.split_once(':')?;
    let code = parse_u32_radix(code_str.trim())?;
    let value = parse_u32_radix(val_str.trim())?;
    let code = u8::try_from(code).ok()?;
    let value = u16::try_from(value).ok()?;
    Some(VcpArg { code, value })
}

fn parse_u32_radix(raw: &str) -> Option<u32> {
    let s = raw.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<u32>().ok()
    }
}

fn parse_theme(raw: &str) -> Option<ThemeMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "dark" => Some(ThemeMode::Dark),
        "light" => Some(ThemeMode::Light),
        "system" => Some(ThemeMode::System),
        _ => None,
    }
}

/// Parses command-line arguments matching `src/Utils.js::processArgs` plus
/// `twinkle-tray-rs` launch/preview flags.
pub fn parse_args<I, S>(args: I) -> CliArgs
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let items: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();
    let mut out = CliArgs::default();

    let mut i = 0;
    while i < items.len() {
        let raw = items[i].as_str();
        let lower = raw.to_ascii_lowercase();

        if lower == "--udp" {
            out.use_udp = true;
        } else if lower == "--list" {
            out.list = true;
        } else if lower == "--all" {
            out.all = true;
        } else if lower == "--usetime" {
            out.use_time = true;
        } else if lower == "--overlay" {
            out.overlay = true;
        } else if lower == "--panel" {
            out.panel = true;
        } else if lower == "--show-on-start" {
            out.show_on_start = true;
        } else if lower == "--mock" {
            out.mock = true;
        } else if lower == "--expand-contrast" {
            out.expand_contrast = true;
        } else if lower == "--settings" {
            out.settings = true;
        } else if lower == "--first-run" {
            out.first_run = true;
        } else if lower == "--intro" {
            out.intro = true;
        } else if let Some(val) = strip_eq_prefix(raw, "--monitornum=") {
            out.monitor_num = val.trim().parse::<u32>().ok();
        } else if let Some(val) = strip_eq_prefix(raw, "--monitorid=") {
            let trimmed = val.trim_matches('"');
            if !trimmed.is_empty() {
                out.monitor_id = Some(trimmed.to_string());
            }
        } else if let Some(val) = strip_eq_prefix(raw, "--set=") {
            if let Ok(n) = val.trim().parse::<f64>() {
                if n.is_finite() {
                    out.brightness = Some(BrightnessOp::Set(n.round() as i32));
                }
            }
        } else if let Some(val) = strip_eq_prefix(raw, "--offset=") {
            if let Ok(n) = val.trim().parse::<f64>() {
                if n.is_finite() {
                    out.brightness = Some(BrightnessOp::Offset(n.round() as i32));
                }
            }
        } else if let Some(val) = strip_eq_prefix(raw, "--vcp=") {
            out.vcp = parse_vcp_arg(val);
        } else if let Some(val) = strip_eq_prefix(raw, "--theme=") {
            out.theme = parse_theme(val);
        } else if lower == "--theme" {
            if let Some(next) = items.get(i + 1) {
                out.theme = parse_theme(next);
                i += 1;
            }
        } else if let Some(val) = strip_eq_prefix(raw, "--render-preview=") {
            let trimmed = val.trim_matches('"');
            if !trimmed.is_empty() {
                out.render_preview = Some(PathBuf::from(trimmed));
            }
        } else if lower == "--render-preview" {
            if let Some(next) = items.get(i + 1) {
                out.render_preview = Some(PathBuf::from(next));
                i += 1;
            }
        } else if let Some(val) = strip_eq_prefix(raw, "--preview-tab=") {
            let trimmed = val.trim_matches('"');
            if !trimmed.is_empty() {
                out.preview_tab = Some(trimmed.to_ascii_lowercase());
            }
        } else if lower == "--preview-tab" {
            if let Some(next) = items.get(i + 1) {
                out.preview_tab = Some(next.to_ascii_lowercase());
                i += 1;
            }
        }

        i += 1;
    }

    out
}

fn strip_eq_prefix<'a>(raw: &'a str, prefix_lower: &str) -> Option<&'a str> {
    debug_assert!(prefix_lower.is_ascii());
    if !prefix_lower.is_ascii() {
        return None;
    }
    let prefix_bytes = prefix_lower.as_bytes();
    let head = raw.as_bytes().get(..prefix_bytes.len())?;
    if head.eq_ignore_ascii_case(prefix_bytes) {
        Some(&raw[prefix_bytes.len()..])
    } else {
        None
    }
}

pub fn serialize_command(cmd: &CliArgs) -> Result<String, PlatformError> {
    Ok(serde_json::to_string(cmd)?)
}

pub fn deserialize_command(raw: &str) -> Result<CliArgs, PlatformError> {
    Ok(serde_json::from_str(raw)?)
}
