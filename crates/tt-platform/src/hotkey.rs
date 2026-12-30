use std::collections::HashMap;
use std::fmt;

use serde_json::Value;
use tt_core::clamp_percent;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS,
};

use crate::PlatformError;

pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;
pub const MOD_NOREPEAT: u32 = 0x4000;

/// Canonical virtual-key codes for native hardware brightness keys (matching Chromium/Electron).
pub const VK_BRIGHTNESS_DOWN: u32 = 0xD8;
pub const VK_BRIGHTNESS_UP: u32 = 0xD9;

const MOD_MASK: u32 = MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_WIN;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyCombo {
    pub modifiers: u32,
    pub vk: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyParseError {
    Empty,
    MissingKey,
    UnknownToken(String),
}

impl fmt::Display for HotkeyParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "empty accelerator string"),
            Self::MissingKey => write!(f, "accelerator contains modifiers but no key"),
            Self::UnknownToken(tok) => write!(f, "unknown accelerator token: {tok}"),
        }
    }
}

impl std::error::Error for HotkeyParseError {}

/// Parses an Electron-style accelerator string such as `"Ctrl+Alt+Up"`,
/// `"CommandOrControl+Shift+B"`, or `"F13"` into Win32 `(modifiers, vk)`.
pub fn parse_accelerator(accel: &str) -> Result<HotkeyCombo, HotkeyParseError> {
    let trimmed = accel.trim();
    if trimmed.is_empty() {
        return Err(HotkeyParseError::Empty);
    }

    let mut modifiers = 0u32;
    let mut vk: Option<u32> = None;

    for raw_part in trimmed.split('+') {
        let part = raw_part.trim();
        if part.is_empty() {
            continue;
        }
        let lower = part.to_ascii_lowercase();
        match lower.as_str() {
            "ctrl" | "control" | "commandorcontrol" | "cmdorctrl" => modifiers |= MOD_CONTROL,
            "alt" | "option" => modifiers |= MOD_ALT,
            "shift" => modifiers |= MOD_SHIFT,
            "super" | "meta" | "win" | "windows" | "command" | "cmd" => modifiers |= MOD_WIN,
            "altgr" => modifiers |= MOD_CONTROL | MOD_ALT,
            _ => {
                let code = parse_key_token(&lower)
                    .ok_or_else(|| HotkeyParseError::UnknownToken(part.to_string()))?;
                vk = Some(code);
            }
        }
    }

    let vk = vk.ok_or(HotkeyParseError::MissingKey)?;
    Ok(HotkeyCombo { modifiers, vk })
}

fn parse_key_token(lower: &str) -> Option<u32> {
    if lower.len() == 1 {
        let ch = lower.as_bytes()[0];
        if ch.is_ascii_lowercase() {
            return Some((ch.to_ascii_uppercase()) as u32);
        }
        if ch.is_ascii_digit() {
            return Some(ch as u32);
        }
        return match ch {
            b'-' => Some(0xBD),  // VK_OEM_MINUS
            b'=' => Some(0xBB),  // VK_OEM_PLUS
            b',' => Some(0xBC),  // VK_OEM_COMMA
            b'.' => Some(0xBE),  // VK_OEM_PERIOD
            b'/' => Some(0xBF),  // VK_OEM_2
            b';' => Some(0xBA),  // VK_OEM_1
            b'\'' => Some(0xDE), // VK_OEM_7
            b'[' => Some(0xDB),  // VK_OEM_4
            b']' => Some(0xDD),  // VK_OEM_6
            b'\\' => Some(0xDC), // VK_OEM_5
            b'`' => Some(0xC0),  // VK_OEM_3
            _ => None,
        };
    }

    if let Some(num_str) = lower.strip_prefix('f') {
        if let Ok(n) = num_str.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Some(0x70 + (n - 1)); // VK_F1..=VK_F24
            }
        }
    }

    if let Some(num_str) = lower
        .strip_prefix("numpad")
        .or_else(|| lower.strip_prefix("num"))
    {
        if let Ok(n) = num_str.parse::<u32>() {
            if n <= 9 {
                return Some(0x60 + n); // VK_NUMPAD0..=VK_NUMPAD9
            }
        }
    }

    match lower {
        "up" => Some(0x26),
        "down" => Some(0x28),
        "left" => Some(0x25),
        "right" => Some(0x27),
        "space" => Some(0x20),
        "enter" | "return" => Some(0x0D),
        "escape" | "esc" => Some(0x1B),
        "tab" => Some(0x09),
        "backspace" => Some(0x08),
        "delete" | "del" => Some(0x2E),
        "insert" | "ins" => Some(0x2D),
        "home" => Some(0x24),
        "end" => Some(0x23),
        "pageup" | "pgup" => Some(0x21),
        "pagedown" | "pgdn" => Some(0x22),
        "plus" => Some(0xBB),
        "minus" => Some(0xBD),
        "volumeup" => Some(0xAF),
        "volumedown" => Some(0xAE),
        "volumemute" => Some(0xAD),
        "medianexttrack" => Some(0xB0),
        "mediaprevioustrack" => Some(0xB1),
        "mediastop" => Some(0xB2),
        "mediaplaypause" => Some(0xB3),
        "brightnessdown" | "brightness_down" => Some(VK_BRIGHTNESS_DOWN),
        "brightnessup" | "brightness_up" => Some(VK_BRIGHTNESS_UP),
        "capslock" => Some(0x14),
        "numlock" => Some(0x90),
        "scrolllock" => Some(0x91),
        "printscreen" | "prtsc" => Some(0x2C),
        "pause" => Some(0x13),
        _ => None,
    }
}

/// Returns `true` when `vk` is a standalone modifier virtual-key code
/// (Shift, Ctrl, Alt/Menu, or Left/Right Win) that cannot be bound alone.
pub fn is_modifier_vk(vk: u32) -> bool {
    matches!(
        vk,
        0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0xA0 | 0xA1 | 0xA2 | 0xA3 | 0xA4 | 0xA5
    )
}

/// Formats a Win32 virtual-key code into a canonical key token accepted by
/// [`parse_accelerator`]. Returns `None` for modifier-only or unsupported keys.
pub fn format_vk_token(vk: u32) -> Option<String> {
    if is_modifier_vk(vk) {
        return None;
    }
    if (0x41..=0x5A).contains(&vk) {
        return Some((vk as u8 as char).to_string());
    }
    if (0x30..=0x39).contains(&vk) {
        return Some((vk as u8 as char).to_string());
    }
    if (0x70..=0x87).contains(&vk) {
        return Some(format!("F{}", vk - 0x70 + 1));
    }
    if (0x60..=0x69).contains(&vk) {
        return Some(format!("Numpad{}", vk - 0x60));
    }
    let tok = match vk {
        0xBD => "-",
        0xBB => "=",
        0xBC => ",",
        0xBE => ".",
        0xBF => "/",
        0xBA => ";",
        0xDE => "'",
        0xDB => "[",
        0xDD => "]",
        0xDC => "\\",
        0xC0 => "`",
        0x26 => "Up",
        0x28 => "Down",
        0x25 => "Left",
        0x27 => "Right",
        0x20 => "Space",
        0x0D => "Enter",
        0x1B => "Escape",
        0x09 => "Tab",
        0x08 => "Backspace",
        0x2E => "Delete",
        0x2D => "Insert",
        0x24 => "Home",
        0x23 => "End",
        0x21 => "PageUp",
        0x22 => "PageDown",
        0xAF => "VolumeUp",
        0xAE => "VolumeDown",
        0xAD => "VolumeMute",
        0xB0 => "MediaNextTrack",
        0xB1 => "MediaPreviousTrack",
        0xB2 => "MediaStop",
        0xB3 => "MediaPlayPause",
        VK_BRIGHTNESS_DOWN => "BrightnessDown",
        VK_BRIGHTNESS_UP => "BrightnessUp",
        0x14 => "CapsLock",
        0x90 => "NumLock",
        0x91 => "ScrollLock",
        0x2C => "PrintScreen",
        0x13 => "Pause",
        _ => return None,
    };
    Some(tok.to_string())
}

/// Converts a captured Win32 `(modifiers, vk)` [`HotkeyCombo`] into a canonical
/// accelerator string (e.g. `"Ctrl+Shift+F9"` or `"BrightnessUp"`) accepted by
/// [`parse_accelerator`]. Returns `None` for modifier-only or unsupported keys.
pub fn format_accelerator(combo: HotkeyCombo) -> Option<String> {
    let key = format_vk_token(combo.vk)?;
    let mods = combo.modifiers & MOD_MASK;
    let mut parts: Vec<&str> = Vec::with_capacity(5);
    if (mods & MOD_CONTROL) != 0 {
        parts.push("Ctrl");
    }
    if (mods & MOD_ALT) != 0 {
        parts.push("Alt");
    }
    if (mods & MOD_SHIFT) != 0 {
        parts.push("Shift");
    }
    if (mods & MOD_WIN) != 0 {
        parts.push("Win");
    }
    parts.push(&key);
    Some(parts.join("+"))
}

/// Parses a single hotkey cycle entry, matching `src/electron.js` and
/// `tests/hotkey-cycle.test.cjs`. Accepts numbers, numeric strings, and
/// legacy single-element arrays like `[0]`; rejects blank, null, invalid,
/// or non-finite values.
pub fn parse_cycle_value(raw: &Value) -> Option<f64> {
    match raw {
        Value::Number(n) => {
            let v = n.as_f64()?;
            v.is_finite().then_some(v)
        }
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            let v = trimmed.parse::<f64>().ok()?;
            v.is_finite().then_some(v)
        }
        Value::Array(items) if items.len() == 1 => parse_cycle_value(&items[0]),
        _ => None,
    }
}

/// Applies a relative offset to a numeric level and clamps to `0..=100`.
pub fn apply_offset(current: f64, delta: f64) -> u8 {
    if !current.is_finite() || !delta.is_finite() {
        return clamp_percent(current.round() as i32);
    }
    clamp_percent((current + delta).round() as i32)
}

/// Tracks per-hotkey preset cycling indices, mirroring `hotkeyCycleIndexes`
/// in `src/electron.js`.
#[derive(Debug, Default)]
pub struct HotkeyCycleState {
    indexes: HashMap<String, usize>,
}

impl HotkeyCycleState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Advances the cycle index for `hotkey_id` (wrapping to 0 at end) and
    /// returns the parsed numeric target value.
    ///
    /// Matches `tests/hotkey-cycle.test.cjs`: starting at index 0 with
    /// `["20", "50"]`, the first call increments to index 1 (`50`), and the
    /// second call wraps to index 0 (`20`).
    pub fn next_value(&mut self, hotkey_id: &str, values: &[Value]) -> Option<f64> {
        if values.is_empty() {
            return None;
        }
        let entry = self.indexes.entry(hotkey_id.to_string()).or_insert(0);
        if *entry >= values.len() - 1 {
            *entry = 0;
        } else {
            *entry += 1;
        }
        parse_cycle_value(&values[*entry])
    }

    /// Advances to the next brightness preset using tolerance matching against
    /// `current`: if `current` is within `tolerance` of the active preset,
    /// moves to the next preset; otherwise resets to index 0.
    pub fn next_brightness_with_tolerance(
        &mut self,
        hotkey_id: &str,
        current: i32,
        values: &[f64],
        tolerance: f64,
    ) -> Option<u8> {
        if values.is_empty() {
            return None;
        }
        let entry = self.indexes.entry(hotkey_id.to_string()).or_insert(0);
        let active = *values.get(*entry).unwrap_or(&values[0]);
        if (current as f64 - active).abs() <= tolerance {
            if *entry >= values.len() - 1 {
                *entry = 0;
            } else {
                *entry += 1;
            }
        } else {
            *entry = 0;
        }
        let target = values[*entry];
        if !target.is_finite() {
            return None;
        }
        Some(clamp_percent(target.round() as i32))
    }

    pub fn reset(&mut self, hotkey_id: &str) {
        self.indexes.remove(hotkey_id);
    }
}

/// Returns `true` for continuous ramp hotkey actions that should repeat smoothly
/// while held (omitting Win32 `MOD_NOREPEAT`), and `false` for discrete actions
/// that must fire once per keypress (setting `MOD_NOREPEAT`).
pub fn hotkey_action_allows_repeat(action: &str) -> bool {
    matches!(
        action,
        "brightness_up"
            | "brightness_down"
            | "contrast_up"
            | "contrast_down"
            | "volume_up"
            | "volume_down"
    )
}

/// Applies the action-aware `MOD_NOREPEAT` policy to a Win32 modifier bitmask.
pub fn modifiers_for_action(modifiers: u32, action: &str) -> u32 {
    let base = modifiers & !MOD_NOREPEAT;
    if hotkey_action_allows_repeat(action) {
        base
    } else {
        base | MOD_NOREPEAT
    }
}

pub fn register_hotkey(hwnd: isize, id: i32, combo: HotkeyCombo) -> Result<(), PlatformError> {
    unsafe {
        RegisterHotKey(
            HWND(hwnd as *mut _),
            id,
            HOT_KEY_MODIFIERS(combo.modifiers),
            combo.vk,
        )
    }
    .map_err(|e| PlatformError::win32("RegisterHotKey", e.code().0 as u32))
}

pub fn unregister_hotkey(hwnd: isize, id: i32) -> Result<(), PlatformError> {
    unsafe { UnregisterHotKey(HWND(hwnd as *mut _), id) }
        .map_err(|e| PlatformError::win32("UnregisterHotKey", e.code().0 as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuous_ramp_actions_omit_mod_norepeat() {
        let base = MOD_CONTROL | MOD_ALT;
        for action in [
            "brightness_up",
            "brightness_down",
            "contrast_up",
            "contrast_down",
            "volume_up",
            "volume_down",
        ] {
            assert!(
                hotkey_action_allows_repeat(action),
                "{action} should allow key repeat"
            );
            assert_eq!(modifiers_for_action(base | MOD_NOREPEAT, action), base);
        }
    }

    #[test]
    fn discrete_actions_set_mod_norepeat() {
        let base = MOD_CONTROL | MOD_ALT;
        for action in [
            "toggle_panel",
            "turn_off_displays",
            "set_brightness",
            "cycle_brightness",
            "toggle_mute",
            "set_input",
            "cycle_input",
            "set_vcp",
        ] {
            assert!(
                !hotkey_action_allows_repeat(action),
                "{action} should disable key repeat"
            );
            assert_eq!(modifiers_for_action(base, action), base | MOD_NOREPEAT);
        }
    }
}
