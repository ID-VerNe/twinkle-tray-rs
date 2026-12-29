use tt_core::{BackdropMode, ThemeMode};
use windows::core::w;
use windows::Win32::Foundation::{BOOL, HWND};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ,
    REG_DWORD, REG_SZ,
};
use windows::Win32::UI::Controls::MARGINS;

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub struct AccentVariants {
    pub base: D2D1_COLOR_F,
    pub light: D2D1_COLOR_F,
    pub light2: D2D1_COLOR_F,
    pub medium: D2D1_COLOR_F,
    pub dark1: D2D1_COLOR_F,
    pub dark: D2D1_COLOR_F,
}

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub is_dark: bool,
    pub window_bg_solid: D2D1_COLOR_F,
    pub window_bg_backdrop: D2D1_COLOR_F,
    pub footer_bg_solid: D2D1_COLOR_F,
    pub footer_bg_backdrop: D2D1_COLOR_F,
    pub border_hairline: D2D1_COLOR_F,
    pub divider: D2D1_COLOR_F,
    pub text_primary: D2D1_COLOR_F,
    pub text_secondary: D2D1_COLOR_F,
    pub text_muted: D2D1_COLOR_F,
    pub track_bg: D2D1_COLOR_F,
    pub thumb_border: D2D1_COLOR_F,
    pub thumb_shadow: D2D1_COLOR_F,
    pub button_bg: D2D1_COLOR_F,
    pub button_hover: D2D1_COLOR_F,
    pub button_active_bg: D2D1_COLOR_F,
    pub button_border: D2D1_COLOR_F,
    pub card_bg: D2D1_COLOR_F,
    pub sidebar_bg_solid: D2D1_COLOR_F,
    pub sidebar_bg_backdrop: D2D1_COLOR_F,
    pub row_hover_bg: D2D1_COLOR_F,
    pub pill_bg: D2D1_COLOR_F,
    pub pill_border: D2D1_COLOR_F,
    pub accent_fill: D2D1_COLOR_F,
    pub accent_hover: D2D1_COLOR_F,
    pub accent_text: D2D1_COLOR_F,
    pub accent_subtle_bg: D2D1_COLOR_F,
    pub status_ok: D2D1_COLOR_F,
    pub status_warn: D2D1_COLOR_F,
    pub status_err: D2D1_COLOR_F,
    #[allow(dead_code)]
    pub danger_hover_bg: D2D1_COLOR_F,
    pub badge_bg: D2D1_COLOR_F,
    pub tooltip_bg: D2D1_COLOR_F,
    pub toggle_off_bg: D2D1_COLOR_F,
    pub toggle_off_border: D2D1_COLOR_F,
    pub overlay_bg: D2D1_COLOR_F,
}

#[inline]
pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

#[inline]
pub const fn rgb(r: u8, g: u8, b: u8) -> D2D1_COLOR_F {
    rgba(r, g, b, 1.0)
}

#[inline]
pub fn with_alpha(c: D2D1_COLOR_F, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { a, ..c }
}

pub fn is_windows_11() -> bool {
    if let Some(build_str) = read_reg_string(
        HKEY_LOCAL_MACHINE,
        w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
        w!("CurrentBuildNumber"),
    ) {
        if let Ok(build) = build_str.trim().parse::<u32>() {
            return build >= 22000;
        }
    }
    true
}

pub fn system_uses_dark_theme() -> bool {
    match read_reg_dword(
        HKEY_CURRENT_USER,
        w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
        w!("AppsUseLightTheme"),
    ) {
        Some(v) => v == 0,
        None => true,
    }
}

pub fn taskbar_uses_dark_theme() -> bool {
    match read_reg_dword(
        HKEY_CURRENT_USER,
        w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
        w!("SystemUsesLightTheme"),
    ) {
        Some(v) => v == 0,
        None => true,
    }
}

pub fn resolve_is_dark(mode: ThemeMode) -> bool {
    match mode {
        ThemeMode::System => system_uses_dark_theme(),
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
    }
}

pub fn read_windows_accent_color() -> (u8, u8, u8) {
    // DWM AccentColor is stored as ABGR DWORD
    if let Some(abgr) = read_reg_dword(
        HKEY_CURRENT_USER,
        w!("SOFTWARE\\Microsoft\\Windows\\DWM"),
        w!("AccentColor"),
    ) {
        let r = (abgr & 0xFF) as u8;
        let g = ((abgr >> 8) & 0xFF) as u8;
        let b = ((abgr >> 16) & 0xFF) as u8;
        if !(r == 0 && g == 0 && b == 0) {
            return (r, g, b);
        }
    }
    // ColorizationColor is stored as ARGB DWORD
    if let Some(argb) = read_reg_dword(
        HKEY_CURRENT_USER,
        w!("SOFTWARE\\Microsoft\\Windows\\DWM"),
        w!("ColorizationColor"),
    ) {
        let r = ((argb >> 16) & 0xFF) as u8;
        let g = ((argb >> 8) & 0xFF) as u8;
        let b = (argb & 0xFF) as u8;
        if !(r == 0 && g == 0 && b == 0) {
            return (r, g, b);
        }
    }
    // Twinkle Tray fallback: #0078D7
    (0x00, 0x78, 0xD7)
}

pub fn compute_accent_variants(r: u8, g: u8, b: u8) -> AccentVariants {
    let (h, s, _l) = rgb_to_hsl(r, g, b);
    // Keep muted system colors legible on Win11 Fluent sliders without losing the user's hue.
    let s_vivid = s.clamp(0.55, 0.92);
    AccentVariants {
        base: rgb(r, g, b),
        light: hsl_to_color(h, s_vivid, 0.56),
        light2: hsl_to_color(h, s_vivid, 0.68),
        medium: hsl_to_color(h, s_vivid, 0.48),
        dark1: hsl_to_color(h, s_vivid, 0.40),
        dark: hsl_to_color(h, (s - 0.10).clamp(0.0, 1.0), 0.275),
    }
}

pub fn build_palette(is_dark: bool, _is_win11: bool, accent_rgb: (u8, u8, u8)) -> Palette {
    let accent = compute_accent_variants(accent_rgb.0, accent_rgb.1, accent_rgb.2);
    let (h, s, _) = rgb_to_hsl(accent_rgb.0, accent_rgb.1, accent_rgb.2);
    let s_vivid = s.clamp(0.55, 0.92);
    if is_dark {
        Palette {
            is_dark: true,
            // Win11 Dark tokens from spec: tray bg #242424, mica base #2f2f2f, titlebar rgba(0,0,0,0.18)
            window_bg_solid: rgb(0x24, 0x24, 0x24),
            window_bg_backdrop: rgba(0x24, 0x24, 0x24, 0.72),
            footer_bg_solid: rgb(0x1E, 0x1E, 0x1E),
            footer_bg_backdrop: rgba(0x00, 0x00, 0x00, 0.22),
            border_hairline: rgba(0xC5, 0xC5, 0xC5, 0.16), // #c5c5c528
            divider: rgba(0xFF, 0xFF, 0xFF, 0.08),
            text_primary: rgb(0xFF, 0xFF, 0xFF),
            text_secondary: rgba(0xFF, 0xFF, 0xFF, 0.78),
            text_muted: rgba(0xFF, 0xFF, 0xFF, 0.56),
            track_bg: rgb(0x9B, 0x9B, 0x9B),
            thumb_border: rgb(0x41, 0x41, 0x41),
            thumb_shadow: rgba(0x00, 0x00, 0x00, 0.60),
            button_bg: rgba(0x8A, 0x8A, 0x8A, 0.17),
            button_hover: rgba(0xFF, 0xFF, 0xFF, 0.09),
            button_active_bg: with_alpha(accent.light2, 0.20),
            button_border: rgba(0x97, 0x97, 0x97, 0.18),
            card_bg: rgba(0xFF, 0xFF, 0xFF, 0.045),
            sidebar_bg_solid: rgb(0x1E, 0x1E, 0x1E),
            sidebar_bg_backdrop: rgba(0x00, 0x00, 0x00, 0.20),
            row_hover_bg: rgba(0xFF, 0xFF, 0xFF, 0.055),
            pill_bg: rgba(0xFF, 0xFF, 0xFF, 0.06),
            pill_border: rgba(0xFF, 0xFF, 0xFF, 0.14),
            accent_fill: accent.light2,
            accent_hover: hsl_to_color(h, s_vivid, 0.76),
            accent_text: accent.light2,
            accent_subtle_bg: with_alpha(accent.light2, 0.18),
            status_ok: rgb(0x6C, 0xCB, 0x5F),
            status_warn: rgb(0xFC, 0xE1, 0x00),
            status_err: rgb(0xFF, 0x99, 0xA4),
            danger_hover_bg: rgba(0xC4, 0x2B, 0x1C, 0.35),
            badge_bg: rgba(0xFF, 0xFF, 0xFF, 0.09),
            tooltip_bg: rgba(0x2B, 0x2B, 0x2B, 0.96),
            toggle_off_bg: rgba(0xFF, 0xFF, 0xFF, 0.06),
            toggle_off_border: rgba(0xFF, 0xFF, 0xFF, 0.45),
            overlay_bg: rgba(0x20, 0x20, 0x20, 0.94),
        }
    } else {
        Palette {
            is_dark: false,
            // Win11 Light tokens from spec: tray bg #f2f2f2, titlebar #eeeeee, track #868686, thumb border #ffffff
            window_bg_solid: rgb(0xF2, 0xF2, 0xF2),
            window_bg_backdrop: rgba(0xF2, 0xF2, 0xF2, 0.76),
            footer_bg_solid: rgb(0xE9, 0xE9, 0xE9),
            footer_bg_backdrop: rgba(0x00, 0x00, 0x00, 0.04),
            border_hairline: rgba(0x41, 0x41, 0x41, 0.22), // #41414144
            divider: rgba(0x00, 0x00, 0x00, 0.10),
            text_primary: rgb(0x1A, 0x1A, 0x1A),
            text_secondary: rgba(0x00, 0x00, 0x00, 0.72),
            text_muted: rgba(0x00, 0x00, 0x00, 0.52),
            track_bg: rgb(0x86, 0x86, 0x86),
            thumb_border: rgb(0xFF, 0xFF, 0xFF),
            thumb_shadow: rgba(0x00, 0x00, 0x00, 0.35),
            button_bg: rgba(0xFF, 0xFF, 0xFF, 0.77),
            button_hover: rgba(0x00, 0x00, 0x00, 0.06),
            button_active_bg: with_alpha(accent.dark1, 0.15),
            button_border: rgba(0x5C, 0x5C, 0x5C, 0.17),
            card_bg: rgba(0xFF, 0xFF, 0xFF, 0.58),
            sidebar_bg_solid: rgb(0xE8, 0xE8, 0xE8),
            sidebar_bg_backdrop: rgba(0x00, 0x00, 0x00, 0.045),
            row_hover_bg: rgba(0x00, 0x00, 0x00, 0.045),
            pill_bg: rgba(0xFF, 0xFF, 0xFF, 0.72),
            pill_border: rgba(0x00, 0x00, 0x00, 0.12),
            accent_fill: accent.dark1,
            accent_hover: accent.medium,
            accent_text: accent.dark1,
            accent_subtle_bg: with_alpha(accent.dark1, 0.14),
            status_ok: rgb(0x0F, 0x7B, 0x0F),
            status_warn: rgb(0x9D, 0x5D, 0x00),
            status_err: rgb(0xC4, 0x2B, 0x1C),
            danger_hover_bg: rgba(0xC4, 0x2B, 0x1C, 0.16),
            badge_bg: rgba(0x00, 0x00, 0x00, 0.06),
            tooltip_bg: rgba(0xFF, 0xFF, 0xFF, 0.96),
            toggle_off_bg: rgba(0x00, 0x00, 0x00, 0.04),
            toggle_off_border: rgba(0x00, 0x00, 0x00, 0.42),
            overlay_bg: rgba(0xF6, 0xF6, 0xF6, 0.96),
        }
    }
}

pub fn apply_dwm_styling(hwnd: HWND, is_dark: bool, backdrop: BackdropMode, round_corners: bool) {
    unsafe {
        let dark_val: BOOL = BOOL::from(is_dark);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_val as *const BOOL).cast(),
            std::mem::size_of::<BOOL>() as u32,
        );

        if round_corners {
            let pref = DWMWCP_ROUND.0;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&pref as *const i32).cast(),
                std::mem::size_of::<i32>() as u32,
            );
        }

        // DWM_SYSTEMBACKDROP_TYPE: 1 = None, 2 = Mica, 3 = Transient Acrylic
        let backdrop_val: i32 = match backdrop {
            BackdropMode::Solid => 1,
            BackdropMode::Mica => 2,
            BackdropMode::Acrylic => 3,
        };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&backdrop_val as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        );

        let margins = match backdrop {
            BackdropMode::Solid => MARGINS {
                cxLeftWidth: 0,
                cxRightWidth: 0,
                cyTopHeight: 0,
                cyBottomHeight: 0,
            },
            BackdropMode::Mica | BackdropMode::Acrylic => MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            },
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
    }
}

fn read_reg_dword(
    root: windows::Win32::System::Registry::HKEY,
    subkey: windows::core::PCWSTR,
    value_name: windows::core::PCWSTR,
) -> Option<u32> {
    unsafe {
        let mut hkey = windows::Win32::System::Registry::HKEY::default();
        if RegOpenKeyExW(root, subkey, 0, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut data: u32 = 0;
        let mut size: u32 = std::mem::size_of::<u32>() as u32;
        let mut kind = REG_DWORD;
        let res = RegQueryValueExW(
            hkey,
            value_name,
            None,
            Some(&mut kind),
            Some((&mut data as *mut u32).cast()),
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);
        if res.is_ok() && kind == REG_DWORD {
            Some(data)
        } else {
            None
        }
    }
}

fn read_reg_string(
    root: windows::Win32::System::Registry::HKEY,
    subkey: windows::core::PCWSTR,
    value_name: windows::core::PCWSTR,
) -> Option<String> {
    unsafe {
        let mut hkey = windows::Win32::System::Registry::HKEY::default();
        if RegOpenKeyExW(root, subkey, 0, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut size: u32 = 0;
        let mut kind = REG_SZ;
        if RegQueryValueExW(
            hkey,
            value_name,
            None,
            Some(&mut kind),
            None,
            Some(&mut size),
        )
        .is_err()
            || size == 0
        {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        let res = RegQueryValueExW(
            hkey,
            value_name,
            None,
            Some(&mut kind),
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);
        if res.is_ok() && kind == REG_SZ {
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            Some(String::from_utf16_lossy(&buf[..len]))
        } else {
            None
        }
    }
}

fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let rf = r as f32 / 255.0;
    let gf = g as f32 / 255.0;
    let bf = b as f32 / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let l = (max + min) * 0.5;
    if (max - min).abs() < 1e-6 {
        return (0.0, 0.0, l);
    }
    let d = max - min;
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if (max - rf).abs() < 1e-6 {
        let mut hh = (gf - bf) / d;
        if gf < bf {
            hh += 6.0;
        }
        hh
    } else if (max - gf).abs() < 1e-6 {
        (bf - rf) / d + 2.0
    } else {
        (rf - gf) / d + 4.0
    };
    (h / 6.0, s, l)
}

fn hue_to_rgb(p: f32, q: f32, mut t: f32) -> f32 {
    if t < 0.0 {
        t += 1.0;
    }
    if t > 1.0 {
        t -= 1.0;
    }
    if t < 1.0 / 6.0 {
        return p + (q - p) * 6.0 * t;
    }
    if t < 0.5 {
        return q;
    }
    if t < 2.0 / 3.0 {
        return p + (q - p) * (2.0 / 3.0 - t) * 6.0;
    }
    p
}

fn hsl_to_color(h: f32, s: f32, l: f32) -> D2D1_COLOR_F {
    let (r, g, b) = if s.abs() < 1e-6 {
        (l, l, l)
    } else {
        let q = if l < 0.5 {
            l * (1.0 + s)
        } else {
            l + s - l * s
        };
        let p = 2.0 * l - q;
        (
            hue_to_rgb(p, q, h + 1.0 / 3.0),
            hue_to_rgb(p, q, h),
            hue_to_rgb(p, q, h - 1.0 / 3.0),
        )
    };
    D2D1_COLOR_F {
        r: r.clamp(0.0, 1.0),
        g: g.clamp(0.0, 1.0),
        b: b.clamp(0.0, 1.0),
        a: 1.0,
    }
}
