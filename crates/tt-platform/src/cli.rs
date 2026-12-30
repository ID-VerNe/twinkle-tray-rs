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
#[serde(default)]
pub struct CliArgs {
    pub monitor_num: Option<u32>,
    pub monitor_id: Option<String>,
    pub all: bool,
    pub brightness: Option<BrightnessOp>,
    pub contrast: Option<u8>,
    pub volume: Option<u8>,
    pub input: Option<u16>,
    pub turn_off_displays: bool,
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
    pub preview_overlay: bool,
    pub classic: bool,
    pub settings: bool,
    pub first_run: bool,
    pub intro: bool,
    pub help: bool,
    pub version: bool,
}

impl CliArgs {
    /// Returns true if any flag represents a monitor-targeted hardware action.
    pub fn has_monitor_action(&self) -> bool {
        self.brightness.is_some()
            || self.contrast.is_some()
            || self.volume.is_some()
            || self.input.is_some()
            || self.vcp.is_some()
    }

    /// Returns true if any flag represents a monitor target selector.
    pub fn has_monitor_target(&self) -> bool {
        self.monitor_id.is_some() || self.monitor_num.is_some() || self.all
    }

    /// Returns true if any flag represents a runtime action that can be
    /// forwarded to an already-running instance.
    pub fn is_action_command(&self) -> bool {
        self.list
            || self.overlay
            || self.panel
            || self.settings
            || self.use_time
            || self.turn_off_displays
            || self.has_monitor_action()
    }

    /// Validates combinations matching `src/Utils.js::handleProcessedArgs` plus
    /// extended display control flags (`--Contrast`, `--Volume`, `--Input`, `--TurnOffDisplays`).
    pub fn validate_command(&self) -> Result<(), &'static str> {
        let has_target = self.has_monitor_target() || self.use_time;
        let has_action = self.has_monitor_action() || self.use_time;
        if !has_target
            && !has_action
            && (self.panel || self.list || self.settings || self.overlay || self.turn_off_displays)
        {
            return Ok(());
        }
        if !has_target {
            return Err("Missing monitor argument.");
        }
        if !has_action {
            return Err("Missing brightness argument.");
        }
        Ok(())
    }
}

/// Returns human-readable CLI usage help text.
pub fn format_help_text() -> &'static str {
    concat!(
        "Twinkle Tray (twinkle-tray-rs) CLI\n",
        "\n",
        "USAGE:\n",
        "  twinkle-tray-rs [OPTIONS]\n",
        "\n",
        "MONITOR TARGETS:\n",
        "  --MonitorNum <N>        Target 1-based monitor index (also --MonitorNum=<N>)\n",
        "  --MonitorID <ID>        Target monitor by ID or name substring (also --MonitorID=<ID>)\n",
        "  --All                   Target all monitors\n",
        "\n",
        "DISPLAY ACTIONS:\n",
        "  --Set <0-100>           Set brightness percentage\n",
        "  --Offset <DELTA>        Adjust brightness by relative delta (e.g. +10, -15)\n",
        "  --Contrast <0-100>      Set monitor contrast percentage\n",
        "  --Volume <0-100>        Set monitor speaker volume percentage\n",
        "  --Input <CODE>          Switch monitor input source (decimal or 0x hex VCP 0x60 value)\n",
        "  --VCP <CODE:VALUE>      Send raw VCP feature value (e.g. 0xD6:5 or 214:5)\n",
        "  --TurnOffDisplays       Put all displays to sleep\n",
        "  --UseTime               Apply scheduled time-of-day brightness rules now\n",
        "\n",
        "UI & QUERY OPTIONS:\n",
        "  --List                  Print detected monitors as JSON\n",
        "  --Overlay               Show the brightness overlay\n",
        "  --Panel                 Open and focus the brightness panel\n",
        "  --Settings              Open the Settings window\n",
        "  --UDP                   Enable UDP command server\n",
        "  --theme <MODE>          Override UI theme (system, dark, light)\n",
        "  --mock                  Use mock monitors (testing/development)\n",
        "  -h, --help              Print this help message and exit\n",
        "  -V, --version           Print version information and exit\n",
    )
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

fn parse_percent_u8(raw: &str) -> Option<u8> {
    let n = raw.trim().parse::<f64>().ok()?;
    if !n.is_finite() || !(0.0..=100.0).contains(&n) {
        return None;
    }
    Some(n.round() as u8)
}

fn parse_theme(raw: &str) -> Option<ThemeMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "dark" => Some(ThemeMode::Dark),
        "light" => Some(ThemeMode::Light),
        "system" => Some(ThemeMode::System),
        _ => None,
    }
}

/// Parses command-line arguments strictly, returning an error on unknown flags,
/// missing flag values, or malformed numeric/VCP arguments.
pub fn parse_args_strict<I, S>(args: I) -> Result<CliArgs, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    parse_args_impl(args, true)
}

/// Parses command-line arguments matching `src/Utils.js::processArgs` plus
/// `twinkle-tray-rs` launch/preview flags (lenient wrapper that ignores invalid tokens).
pub fn parse_args<I, S>(args: I) -> CliArgs
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    parse_args_impl(args, false).unwrap_or_default()
}

fn parse_args_impl<I, S>(args: I, strict: bool) -> Result<CliArgs, String>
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

        // Boolean flags
        if raw == "-h" || lower == "--help" {
            out.help = true;
            i += 1;
            continue;
        } else if raw == "-V" || lower == "--version" {
            out.version = true;
            i += 1;
            continue;
        } else if lower == "--udp" {
            out.use_udp = true;
            i += 1;
            continue;
        } else if lower == "--list" {
            out.list = true;
            i += 1;
            continue;
        } else if lower == "--all" {
            out.all = true;
            i += 1;
            continue;
        } else if lower == "--usetime" {
            out.use_time = true;
            i += 1;
            continue;
        } else if lower == "--turnoffdisplays" {
            out.turn_off_displays = true;
            i += 1;
            continue;
        } else if lower == "--overlay" {
            out.overlay = true;
            i += 1;
            continue;
        } else if lower == "--panel" {
            out.panel = true;
            i += 1;
            continue;
        } else if lower == "--show-on-start" {
            out.show_on_start = true;
            i += 1;
            continue;
        } else if lower == "--mock" {
            out.mock = true;
            i += 1;
            continue;
        } else if lower == "--expand-contrast" {
            out.expand_contrast = true;
            i += 1;
            continue;
        } else if lower == "--settings" {
            out.settings = true;
            i += 1;
            continue;
        } else if lower == "--first-run" {
            out.first_run = true;
            i += 1;
            continue;
        } else if lower == "--intro" {
            out.intro = true;
            i += 1;
            continue;
        } else if lower == "--preview-overlay" {
            out.preview_overlay = true;
            i += 1;
            continue;
        } else if lower == "--classic" {
            out.classic = true;
            i += 1;
            continue;
        }

        // Value flags supporting both `--Flag=value` and `--Flag value`
        let (flag_name, inline_val) = if let Some((name, val)) = raw.split_once('=') {
            (name.to_ascii_lowercase(), Some(val))
        } else {
            (lower.clone(), None)
        };

        let take_value = |idx: &mut usize| -> Result<&str, String> {
            if let Some(val) = inline_val {
                if val.trim().is_empty() {
                    return Err(format!("Missing value for flag '{raw}'."));
                }
                Ok(val)
            } else if let Some(next) = items.get(*idx + 1) {
                *idx += 1;
                Ok(next.as_str())
            } else {
                Err(format!("Missing value for flag '{raw}'."))
            }
        };

        match flag_name.as_str() {
            "--monitornum" => match take_value(&mut i) {
                Ok(val) => match val.trim().parse::<u32>() {
                    Ok(n) if n >= 1 => out.monitor_num = Some(n),
                    _ if strict => {
                        return Err(format!(
                            "Invalid --MonitorNum value '{val}': expected positive integer."
                        ));
                    }
                    _ => {}
                },
                Err(e) if strict => return Err(e),
                Err(_) => {}
            },
            "--monitorid" => match take_value(&mut i) {
                Ok(val) => {
                    let trimmed = val.trim().trim_matches('"');
                    if !trimmed.is_empty() {
                        out.monitor_id = Some(trimmed.to_string());
                    } else if strict {
                        return Err("Invalid --MonitorID value: cannot be empty.".to_string());
                    }
                }
                Err(e) if strict => return Err(e),
                Err(_) => {}
            },
            "--set" => match take_value(&mut i) {
                Ok(val) => match val.trim().parse::<f64>() {
                    Ok(n) if n.is_finite() => {
                        out.brightness = Some(BrightnessOp::Set(n.round() as i32));
                    }
                    _ if strict => {
                        return Err(format!("Invalid --Set value '{val}': expected a number."));
                    }
                    _ => {}
                },
                Err(e) if strict => return Err(e),
                Err(_) => {}
            },
            "--offset" => match take_value(&mut i) {
                Ok(val) => match val.trim().parse::<f64>() {
                    Ok(n) if n.is_finite() => {
                        out.brightness = Some(BrightnessOp::Offset(n.round() as i32));
                    }
                    _ if strict => {
                        return Err(format!(
                            "Invalid --Offset value '{val}': expected a number."
                        ));
                    }
                    _ => {}
                },
                Err(e) if strict => return Err(e),
                Err(_) => {}
            },
            "--contrast" => match take_value(&mut i) {
                Ok(val) => match parse_percent_u8(val) {
                    Some(n) => out.contrast = Some(n),
                    None if strict => {
                        return Err(format!(
                            "Invalid --Contrast value '{val}': expected a number between 0 and 100."
                        ));
                    }
                    None => {}
                },
                Err(e) if strict => return Err(e),
                Err(_) => {}
            },
            "--volume" => match take_value(&mut i) {
                Ok(val) => match parse_percent_u8(val) {
                    Some(n) => out.volume = Some(n),
                    None if strict => {
                        return Err(format!(
                            "Invalid --Volume value '{val}': expected a number between 0 and 100."
                        ));
                    }
                    None => {}
                },
                Err(e) if strict => return Err(e),
                Err(_) => {}
            },
            "--input" => match take_value(&mut i) {
                Ok(val) => {
                    let parsed = parse_u32_radix(val.trim().trim_matches('"'))
                        .and_then(|v| u16::try_from(v).ok());
                    match parsed {
                        Some(code) => out.input = Some(code),
                        None if strict => {
                            return Err(format!(
                                "Invalid --Input value '{val}': expected a 16-bit decimal or 0x hex code."
                            ));
                        }
                        None => {}
                    }
                }
                Err(e) if strict => return Err(e),
                Err(_) => {}
            },
            "--vcp" => match take_value(&mut i) {
                Ok(val) => match parse_vcp_arg(val) {
                    Some(vcp) => out.vcp = Some(vcp),
                    None if strict => {
                        return Err(format!(
                            "Invalid --VCP value '{val}': expected CODE:VALUE (e.g. 0xD6:5)."
                        ));
                    }
                    None => {}
                },
                Err(e) if strict => return Err(e),
                Err(_) => {}
            },
            "--theme" => match take_value(&mut i) {
                Ok(val) => match parse_theme(val) {
                    Some(t) => out.theme = Some(t),
                    None if strict => {
                        return Err(format!(
                            "Invalid --theme value '{val}': expected system, dark, or light."
                        ));
                    }
                    None => {}
                },
                Err(e) if strict => return Err(e),
                Err(_) => {}
            },
            "--render-preview" => match take_value(&mut i) {
                Ok(val) => {
                    let trimmed = val.trim().trim_matches('"');
                    if !trimmed.is_empty() {
                        out.render_preview = Some(PathBuf::from(trimmed));
                    } else if strict {
                        return Err(
                            "Invalid --render-preview value: path cannot be empty.".to_string()
                        );
                    }
                }
                Err(e) if strict => return Err(e),
                Err(_) => {}
            },
            "--preview-tab" => match take_value(&mut i) {
                Ok(val) => {
                    let trimmed = val.trim().trim_matches('"');
                    if !trimmed.is_empty() {
                        out.preview_tab = Some(trimmed.to_ascii_lowercase());
                    } else if strict {
                        return Err("Invalid --preview-tab value: cannot be empty.".to_string());
                    }
                }
                Err(e) if strict => return Err(e),
                Err(_) => {}
            },
            _ => {
                if strict {
                    return Err(format!(
                        "Unknown argument '{raw}'. Run with --help for usage."
                    ));
                }
            }
        }

        i += 1;
    }

    Ok(out)
}

pub fn serialize_command(cmd: &CliArgs) -> Result<String, PlatformError> {
    Ok(serde_json::to_string(cmd)?)
}

pub fn deserialize_command(raw: &str) -> Result<CliArgs, PlatformError> {
    Ok(serde_json::from_str(raw)?)
}
