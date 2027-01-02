use tt_core::{BackdropMode, ThemeMode};
use windows::core::w;
use windows::Win32::Foundation::{BOOL, HWND};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    GetSysColor, COLOR_BTNFACE, COLOR_BTNTEXT, COLOR_GRAYTEXT, COLOR_HIGHLIGHT,
    COLOR_HIGHLIGHTTEXT, COLOR_HOTLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ,
    REG_DWORD, REG_SZ,
};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW, HIGHCONTRASTW_FLAGS};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

#[derive(Debug, Clone, Copy)]
pub struct AccentVariants {
    pub light2: D2D1_COLOR_F,
    pub dark1: D2D1_COLOR_F,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub is_dark: bool,
    pub is_high_contrast: bool,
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
    pub button_hover_fg: D2D1_COLOR_F,
    pub button_active_bg: D2D1_COLOR_F,
    pub button_active_fg: D2D1_COLOR_F,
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
    pub link_hover_fg: D2D1_COLOR_F,
    pub accent_subtle_bg: D2D1_COLOR_F,
    pub on_accent_fg: D2D1_COLOR_F,
    pub status_ok: D2D1_COLOR_F,
    pub status_warn: D2D1_COLOR_F,
    pub status_warn_border: D2D1_COLOR_F,
    pub status_err: D2D1_COLOR_F,
    pub status_err_border: D2D1_COLOR_F,
    pub danger_hover_bg: D2D1_COLOR_F,
    pub danger_hover_fg: D2D1_COLOR_F,
    pub hotkey_ring_border: D2D1_COLOR_F,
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
    ) && let Ok(build) = build_str.trim().parse::<u32>()
    {
        return build >= 22000;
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

pub const TEXT_SCALE_MIN: f32 = 1.0;
pub const TEXT_SCALE_MAX: f32 = 2.25;

/// Converts a raw registry `TextScaleFactor` percentage (100–225) to a clamped multiplier `[1.0, 2.25]`.
pub fn clamp_text_scale_factor(raw_percent: Option<u32>) -> f32 {
    match raw_percent {
        Some(pct) => (pct as f32 / 100.0).clamp(TEXT_SCALE_MIN, TEXT_SCALE_MAX),
        None => TEXT_SCALE_MIN,
    }
}

/// Reads Windows "Make text bigger" scale factor from `HKCU\Software\Microsoft\Accessibility\TextScaleFactor`.
pub fn read_text_scale_factor() -> f32 {
    clamp_text_scale_factor(read_reg_dword(
        HKEY_CURRENT_USER,
        w!("Software\\Microsoft\\Accessibility"),
        w!("TextScaleFactor"),
    ))
}

#[inline]
pub fn srgb_channel_to_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// WCAG 2.2 relative luminance for an opaque sRGB color.
#[inline]
pub fn relative_luminance(c: D2D1_COLOR_F) -> f32 {
    0.2126 * srgb_channel_to_linear(c.r)
        + 0.7152 * srgb_channel_to_linear(c.g)
        + 0.0722 * srgb_channel_to_linear(c.b)
}

/// Alpha-composites `fg` over an opaque `bg` in sRGB space.
#[inline]
pub fn composite_over(fg: D2D1_COLOR_F, bg: D2D1_COLOR_F) -> D2D1_COLOR_F {
    let a = fg.a.clamp(0.0, 1.0);
    let inv = 1.0 - a;
    D2D1_COLOR_F {
        r: (fg.r * a + bg.r * inv).clamp(0.0, 1.0),
        g: (fg.g * a + bg.g * inv).clamp(0.0, 1.0),
        b: (fg.b * a + bg.b * inv).clamp(0.0, 1.0),
        a: 1.0,
    }
}

/// WCAG 2.2 contrast ratio between `fg` (composited over `bg` when translucent) and opaque `bg`.
#[inline]
pub fn contrast_ratio(fg: D2D1_COLOR_F, bg: D2D1_COLOR_F) -> f32 {
    let fg_eff = if fg.a < 0.999 {
        composite_over(fg, bg)
    } else {
        fg
    };
    let l1 = relative_luminance(fg_eff);
    let l2 = relative_luminance(bg);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

/// Picks `#FFFFFF` or `#141414`, whichever achieves higher WCAG contrast over `bg`.
#[inline]
pub fn best_on_accent_fg(bg: D2D1_COLOR_F) -> D2D1_COLOR_F {
    let white = rgb(0xFF, 0xFF, 0xFF);
    let dark = rgb(0x14, 0x14, 0x14);
    if contrast_ratio(white, bg) >= contrast_ratio(dark, bg) {
        white
    } else {
        dark
    }
}

fn solve_hsl_lightness_for_contrast(
    h: f32,
    s: f32,
    start_l: f32,
    search_lighter: bool,
    backgrounds: &[D2D1_COLOR_F],
    min_ratio: f32,
    require_on_accent_text: bool,
) -> D2D1_COLOR_F {
    let meets = |l: f32| -> bool {
        let col = hsl_to_color(h, s, l);
        let bg_ok = backgrounds
            .iter()
            .all(|&bg| contrast_ratio(col, bg) >= min_ratio);
        if !bg_ok {
            return false;
        }
        if require_on_accent_text {
            let fg = best_on_accent_fg(col);
            contrast_ratio(fg, col) >= 4.5
        } else {
            true
        }
    };

    if meets(start_l) {
        return hsl_to_color(h, s, start_l);
    }

    if search_lighter {
        let mut lo = start_l;
        let mut hi = 1.0f32;
        if !meets(hi) {
            return rgb(0xFF, 0xFF, 0xFF);
        }
        for _ in 0..24 {
            let mid = (lo + hi) * 0.5;
            if meets(mid) {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        hsl_to_color(h, s, hi)
    } else {
        let mut lo = 0.0f32;
        let mut hi = start_l;
        if !meets(lo) {
            return rgb(0x00, 0x00, 0x00);
        }
        for _ in 0..24 {
            let mid = (lo + hi) * 0.5;
            if meets(mid) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        hsl_to_color(h, s, lo)
    }
}

/// Returns true when Windows High Contrast mode (`SPI_GETHIGHCONTRAST`) is currently active.
pub fn is_high_contrast_active() -> bool {
    unsafe {
        let mut hc = HIGHCONTRASTW {
            cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
            dwFlags: HIGHCONTRASTW_FLAGS(0),
            lpszDefaultScheme: windows::core::PWSTR::null(),
        };
        if SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some((&mut hc as *mut HIGHCONTRASTW).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
        {
            (hc.dwFlags & HCF_HIGHCONTRASTON) != HIGHCONTRASTW_FLAGS(0)
        } else {
            false
        }
    }
}

#[inline]
fn sys_color(index: windows::Win32::Graphics::Gdi::SYS_COLOR_INDEX) -> D2D1_COLOR_F {
    let raw = unsafe { GetSysColor(index) };
    let r = (raw & 0xFF) as u8;
    let g = ((raw >> 8) & 0xFF) as u8;
    let b = ((raw >> 16) & 0xFF) as u8;
    rgb(r, g, b)
}

/// Pure builder for a Windows High Contrast `Palette` from explicit system colors.
#[allow(clippy::too_many_arguments)]
pub fn build_high_contrast_palette_from_colors(
    window: D2D1_COLOR_F,
    window_text: D2D1_COLOR_F,
    highlight: D2D1_COLOR_F,
    highlight_text: D2D1_COLOR_F,
    btn_face: D2D1_COLOR_F,
    btn_text: D2D1_COLOR_F,
    gray_text: D2D1_COLOR_F,
    hotlight: D2D1_COLOR_F,
) -> Palette {
    let is_dark = relative_luminance(window) < 0.5;
    let muted = if contrast_ratio(gray_text, window) >= 4.5 {
        gray_text
    } else {
        window_text
    };
    let link = if contrast_ratio(hotlight, window) >= 4.5 {
        hotlight
    } else {
        window_text
    };
    let link_hover_fg =
        if contrast_ratio(link, window) >= 4.5 && contrast_ratio(link, btn_face) >= 4.5 {
            link
        } else if contrast_ratio(window_text, btn_face) >= 4.5 {
            window_text
        } else {
            btn_text
        };
    let highlight_meets_3 = contrast_ratio(highlight, window) >= 3.0;
    let accent_fill = if highlight_meets_3 {
        highlight
    } else {
        window_text
    };
    let on_accent_fg = if highlight_meets_3 {
        if contrast_ratio(highlight_text, accent_fill) >= 4.5 {
            highlight_text
        } else {
            best_on_accent_fg(accent_fill)
        }
    } else if contrast_ratio(window, accent_fill) >= 4.5 {
        window
    } else {
        best_on_accent_fg(accent_fill)
    };
    let hotkey_ring_border = accent_fill;

    Palette {
        is_dark,
        is_high_contrast: true,
        window_bg_solid: window,
        window_bg_backdrop: window,
        footer_bg_solid: window,
        footer_bg_backdrop: window,
        border_hairline: window_text,
        divider: window_text,
        text_primary: window_text,
        text_secondary: window_text,
        text_muted: muted,
        track_bg: window_text,
        thumb_border: window_text,
        thumb_shadow: window,
        button_bg: btn_face,
        button_hover: highlight,
        button_hover_fg: highlight_text,
        button_active_bg: highlight,
        button_active_fg: highlight_text,
        button_border: btn_text,
        card_bg: window,
        sidebar_bg_solid: window,
        sidebar_bg_backdrop: window,
        row_hover_bg: btn_face,
        pill_bg: btn_face,
        pill_border: btn_text,
        accent_fill,
        accent_hover: accent_fill,
        accent_text: link,
        link_hover_fg,
        accent_subtle_bg: btn_face,
        on_accent_fg,
        status_ok: window_text,
        status_warn: link,
        status_warn_border: link,
        status_err: link,
        status_err_border: link,
        danger_hover_bg: highlight,
        danger_hover_fg: highlight_text,
        hotkey_ring_border,
        badge_bg: btn_face,
        tooltip_bg: window,
        toggle_off_bg: btn_face,
        toggle_off_border: btn_text,
        overlay_bg: window,
    }
}

/// Builds an opaque `Palette` mapped directly from Windows `GetSysColor` High Contrast tokens.
pub fn build_high_contrast_palette() -> Palette {
    build_high_contrast_palette_from_colors(
        sys_color(COLOR_WINDOW),
        sys_color(COLOR_WINDOWTEXT),
        sys_color(COLOR_HIGHLIGHT),
        sys_color(COLOR_HIGHLIGHTTEXT),
        sys_color(COLOR_BTNFACE),
        sys_color(COLOR_BTNTEXT),
        sys_color(COLOR_GRAYTEXT),
        sys_color(COLOR_HOTLIGHT),
    )
}

pub fn compute_accent_variants(r: u8, g: u8, b: u8) -> AccentVariants {
    let (h, s, _l) = rgb_to_hsl(r, g, b);
    // Preserve achromatic accents while keeping chromatic accents vivid enough on Fluent surfaces.
    let s_vivid = if s < 0.05 { 0.0 } else { s.clamp(0.55, 0.92) };
    let dark_win = rgb(0x24, 0x24, 0x24);
    let dark_card = composite_over(rgba(0xFF, 0xFF, 0xFF, 0.045), dark_win);
    let dark_sb = rgb(0x1E, 0x1E, 0x1E);
    let light_win = rgb(0xF2, 0xF2, 0xF2);
    let light_card = composite_over(rgba(0xFF, 0xFF, 0xFF, 0.58), light_win);
    let light_sb = rgb(0xE8, 0xE8, 0xE8);

    let light2 = solve_hsl_lightness_for_contrast(
        h,
        s_vivid,
        0.68,
        true,
        &[dark_win, dark_card, dark_sb],
        3.0,
        true,
    );
    let dark1 = solve_hsl_lightness_for_contrast(
        h,
        s_vivid,
        0.40,
        false,
        &[light_win, light_card, light_sb],
        3.0,
        true,
    );
    AccentVariants { light2, dark1 }
}

pub fn build_palette(is_dark: bool, accent_rgb: (u8, u8, u8)) -> Palette {
    let accent = compute_accent_variants(accent_rgb.0, accent_rgb.1, accent_rgb.2);
    let (h, s, _) = rgb_to_hsl(accent_rgb.0, accent_rgb.1, accent_rgb.2);
    let s_vivid = if s < 0.05 { 0.0 } else { s.clamp(0.55, 0.92) };
    if is_dark {
        let window_bg_solid = rgb(0x24, 0x24, 0x24);
        let card_bg = rgba(0xFF, 0xFF, 0xFF, 0.045);
        let card_bg_opaque = composite_over(card_bg, window_bg_solid);
        let sidebar_bg_solid = rgb(0x1E, 0x1E, 0x1E);

        let accent_fill = accent.light2;
        let accent_subtle_bg = with_alpha(accent_fill, 0.18);
        let button_active_bg = with_alpha(accent_fill, 0.20);
        let row_hover_bg = rgba(0xFF, 0xFF, 0xFF, 0.055);
        let badge_bg = rgba(0xFF, 0xFF, 0xFF, 0.09);
        let subtle_on_win = composite_over(accent_subtle_bg, window_bg_solid);
        let subtle_on_card = composite_over(accent_subtle_bg, card_bg_opaque);
        let subtle_on_sb = composite_over(accent_subtle_bg, sidebar_bg_solid);
        let active_on_win = composite_over(button_active_bg, window_bg_solid);
        let active_on_card = composite_over(button_active_bg, card_bg_opaque);
        let active_on_sb = composite_over(button_active_bg, sidebar_bg_solid);
        let badge_on_card = composite_over(badge_bg, card_bg_opaque);
        let row_hover_on_win = composite_over(row_hover_bg, window_bg_solid);
        let row_hover_on_card = composite_over(row_hover_bg, card_bg_opaque);
        let row_hover_on_sb = composite_over(row_hover_bg, sidebar_bg_solid);
        let accent_text = solve_hsl_lightness_for_contrast(
            h,
            s_vivid,
            0.70,
            true,
            &[
                window_bg_solid,
                card_bg_opaque,
                sidebar_bg_solid,
                subtle_on_win,
                subtle_on_card,
                subtle_on_sb,
                active_on_win,
                active_on_card,
                active_on_sb,
                badge_on_card,
            ],
            4.5,
            false,
        );
        let link_hover_fg = solve_hsl_lightness_for_contrast(
            h,
            s_vivid,
            0.78,
            true,
            &[
                window_bg_solid,
                card_bg_opaque,
                sidebar_bg_solid,
                row_hover_on_win,
                row_hover_on_card,
                row_hover_on_sb,
            ],
            4.5,
            false,
        );
        let accent_hover = solve_hsl_lightness_for_contrast(
            h,
            s_vivid,
            0.76,
            true,
            &[window_bg_solid, card_bg_opaque, sidebar_bg_solid],
            3.0,
            true,
        );
        let on_accent_fg = best_on_accent_fg(accent_fill);
        let status_warn = rgb(0xFC, 0xE1, 0x00);
        let status_err = rgb(0xFF, 0x99, 0xA4);

        Palette {
            is_dark: true,
            is_high_contrast: false,
            window_bg_solid,
            window_bg_backdrop: rgba(0x24, 0x24, 0x24, 0.72),
            footer_bg_solid: rgb(0x1E, 0x1E, 0x1E),
            footer_bg_backdrop: rgba(0x00, 0x00, 0x00, 0.22),
            border_hairline: rgba(0xC5, 0xC5, 0xC5, 0.16),
            divider: rgba(0xFF, 0xFF, 0xFF, 0.08),
            text_primary: rgb(0xFF, 0xFF, 0xFF),
            text_secondary: rgba(0xFF, 0xFF, 0xFF, 0.80),
            text_muted: rgba(0xFF, 0xFF, 0xFF, 0.68),
            track_bg: rgb(0x9B, 0x9B, 0x9B),
            thumb_border: rgb(0x8E, 0x8E, 0x8E),
            thumb_shadow: rgba(0x00, 0x00, 0x00, 0.60),
            button_bg: rgba(0x8A, 0x8A, 0x8A, 0.17),
            button_hover: rgba(0xFF, 0xFF, 0xFF, 0.09),
            button_hover_fg: rgb(0xFF, 0xFF, 0xFF),
            button_active_bg,
            button_active_fg: accent_text,
            button_border: rgba(0xFF, 0xFF, 0xFF, 0.45),
            card_bg,
            sidebar_bg_solid,
            sidebar_bg_backdrop: rgba(0x00, 0x00, 0x00, 0.20),
            row_hover_bg,
            pill_bg: rgba(0xFF, 0xFF, 0xFF, 0.06),
            pill_border: rgba(0xFF, 0xFF, 0xFF, 0.45),
            accent_fill,
            accent_hover,
            accent_text,
            link_hover_fg,
            accent_subtle_bg,
            on_accent_fg,
            status_ok: rgb(0x6C, 0xCB, 0x5F),
            status_warn,
            status_warn_border: status_warn,
            status_err,
            status_err_border: status_err,
            danger_hover_bg: rgba(0xC4, 0x2B, 0x1C, 0.35),
            danger_hover_fg: status_err,
            hotkey_ring_border: accent_fill,
            badge_bg,
            tooltip_bg: rgba(0x2B, 0x2B, 0x2B, 0.96),
            toggle_off_bg: rgba(0xFF, 0xFF, 0xFF, 0.06),
            toggle_off_border: rgba(0xFF, 0xFF, 0xFF, 0.56),
            overlay_bg: rgba(0x20, 0x20, 0x20, 0.94),
        }
    } else {
        let window_bg_solid = rgb(0xF2, 0xF2, 0xF2);
        let card_bg = rgba(0xFF, 0xFF, 0xFF, 0.58);
        let card_bg_opaque = composite_over(card_bg, window_bg_solid);
        let sidebar_bg_solid = rgb(0xE8, 0xE8, 0xE8);

        let accent_fill = accent.dark1;
        let accent_subtle_bg = with_alpha(accent_fill, 0.14);
        let button_active_bg = with_alpha(accent_fill, 0.15);
        let row_hover_bg = rgba(0x00, 0x00, 0x00, 0.045);
        let badge_bg = rgba(0x00, 0x00, 0x00, 0.06);
        let subtle_on_win = composite_over(accent_subtle_bg, window_bg_solid);
        let subtle_on_card = composite_over(accent_subtle_bg, card_bg_opaque);
        let subtle_on_sb = composite_over(accent_subtle_bg, sidebar_bg_solid);
        let active_on_win = composite_over(button_active_bg, window_bg_solid);
        let active_on_card = composite_over(button_active_bg, card_bg_opaque);
        let active_on_sb = composite_over(button_active_bg, sidebar_bg_solid);
        let badge_on_card = composite_over(badge_bg, card_bg_opaque);
        let row_hover_on_win = composite_over(row_hover_bg, window_bg_solid);
        let row_hover_on_card = composite_over(row_hover_bg, card_bg_opaque);
        let row_hover_on_sb = composite_over(row_hover_bg, sidebar_bg_solid);
        let accent_text = solve_hsl_lightness_for_contrast(
            h,
            s_vivid,
            0.38,
            false,
            &[
                window_bg_solid,
                card_bg_opaque,
                sidebar_bg_solid,
                subtle_on_win,
                subtle_on_card,
                subtle_on_sb,
                active_on_win,
                active_on_card,
                active_on_sb,
                badge_on_card,
            ],
            4.5,
            false,
        );
        let link_hover_fg = solve_hsl_lightness_for_contrast(
            h,
            s_vivid,
            0.30,
            false,
            &[
                window_bg_solid,
                card_bg_opaque,
                sidebar_bg_solid,
                row_hover_on_win,
                row_hover_on_card,
                row_hover_on_sb,
            ],
            4.5,
            false,
        );
        let accent_hover = solve_hsl_lightness_for_contrast(
            h,
            s_vivid,
            0.44,
            false,
            &[window_bg_solid, card_bg_opaque, sidebar_bg_solid],
            3.0,
            true,
        );
        let on_accent_fg = best_on_accent_fg(accent_fill);
        let status_warn = rgb(0x8A, 0x4F, 0x00);
        let status_err = rgb(0xC4, 0x2B, 0x1C);
        let danger_hover_fg = rgb(0x9A, 0x1B, 0x10);

        Palette {
            is_dark: false,
            is_high_contrast: false,
            window_bg_solid,
            window_bg_backdrop: rgba(0xF2, 0xF2, 0xF2, 0.76),
            footer_bg_solid: rgb(0xE9, 0xE9, 0xE9),
            footer_bg_backdrop: rgba(0x00, 0x00, 0x00, 0.04),
            border_hairline: rgba(0x41, 0x41, 0x41, 0.22),
            divider: rgba(0x00, 0x00, 0x00, 0.10),
            text_primary: rgb(0x1A, 0x1A, 0x1A),
            text_secondary: rgba(0x00, 0x00, 0x00, 0.74),
            text_muted: rgba(0x00, 0x00, 0x00, 0.62),
            track_bg: rgb(0x76, 0x76, 0x76),
            thumb_border: rgb(0x6E, 0x6E, 0x6E),
            thumb_shadow: rgba(0x00, 0x00, 0x00, 0.35),
            button_bg: rgba(0xFF, 0xFF, 0xFF, 0.77),
            button_hover: rgba(0x00, 0x00, 0x00, 0.06),
            button_hover_fg: rgb(0x1A, 0x1A, 0x1A),
            button_active_bg,
            button_active_fg: accent_text,
            button_border: rgba(0x00, 0x00, 0x00, 0.48),
            card_bg,
            sidebar_bg_solid,
            sidebar_bg_backdrop: rgba(0x00, 0x00, 0x00, 0.045),
            row_hover_bg,
            pill_bg: rgba(0xFF, 0xFF, 0xFF, 0.72),
            pill_border: rgba(0x00, 0x00, 0x00, 0.48),
            accent_fill,
            accent_hover,
            accent_text,
            link_hover_fg,
            accent_subtle_bg,
            on_accent_fg,
            status_ok: rgb(0x0F, 0x7B, 0x0F),
            status_warn,
            status_warn_border: status_warn,
            status_err,
            status_err_border: status_err,
            danger_hover_bg: rgba(0xC4, 0x2B, 0x1C, 0.16),
            danger_hover_fg,
            hotkey_ring_border: accent_fill,
            badge_bg,
            tooltip_bg: rgba(0xFF, 0xFF, 0xFF, 0.96),
            toggle_off_bg: rgba(0x00, 0x00, 0x00, 0.04),
            toggle_off_border: rgba(0x00, 0x00, 0x00, 0.50),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_scale_factor_clamps_missing_low_and_high_values() {
        assert!((clamp_text_scale_factor(None) - 1.0).abs() < 1e-6);
        assert!((clamp_text_scale_factor(Some(50)) - 1.0).abs() < 1e-6);
        assert!((clamp_text_scale_factor(Some(100)) - 1.0).abs() < 1e-6);
        assert!((clamp_text_scale_factor(Some(150)) - 1.5).abs() < 1e-6);
        assert!((clamp_text_scale_factor(Some(200)) - 2.0).abs() < 1e-6);
        assert!((clamp_text_scale_factor(Some(225)) - 2.25).abs() < 1e-6);
        assert!((clamp_text_scale_factor(Some(350)) - 2.25).abs() < 1e-6);
    }

    #[test]
    fn wcag_contrast_solver_passes_extreme_accents_in_light_and_dark() {
        let accents = [
            (0xFF, 0xFF, 0x00), // #FFFF00
            (0x00, 0xFF, 0xFF), // #00FFFF
            (0xFF, 0x00, 0xFF), // #FF00FF
            (0x10, 0x10, 0x10), // #101010
            (0xF0, 0xF0, 0xF0), // #F0F0F0
            (0x00, 0x78, 0xD7), // Default Windows blue
        ];

        for is_dark in [false, true] {
            for accent in accents {
                let p = build_palette(is_dark, accent);
                let card_opaque = composite_over(p.card_bg, p.window_bg_solid);
                let subtle_on_win = composite_over(p.accent_subtle_bg, p.window_bg_solid);
                let subtle_on_card = composite_over(p.accent_subtle_bg, card_opaque);
                let subtle_on_sb = composite_over(p.accent_subtle_bg, p.sidebar_bg_solid);

                // Text contrast >= 4.5:1
                for bg in [
                    p.window_bg_solid,
                    card_opaque,
                    p.sidebar_bg_solid,
                    subtle_on_win,
                    subtle_on_card,
                    subtle_on_sb,
                ] {
                    let ratio = contrast_ratio(p.accent_text, bg);
                    assert!(
                        ratio >= 4.5,
                        "accent_text failed ({ratio:.2}:1) for is_dark={is_dark}, accent={accent:?}"
                    );
                }

                // Active control label contrast >= 4.5:1
                let on_accent = contrast_ratio(p.on_accent_fg, p.accent_fill);
                assert!(
                    on_accent >= 4.5,
                    "on_accent_fg failed ({on_accent:.2}:1) for is_dark={is_dark}, accent={accent:?}"
                );

                // Non-text UI component contrast >= 3.0:1
                for bg in [p.window_bg_solid, card_opaque, p.sidebar_bg_solid] {
                    let fill_ratio = contrast_ratio(p.accent_fill, bg);
                    assert!(
                        fill_ratio >= 3.0,
                        "accent_fill failed ({fill_ratio:.2}:1) for is_dark={is_dark}, accent={accent:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn base_tokens_meet_wcag_aa_in_light_and_dark() {
        for is_dark in [false, true] {
            let p = build_palette(is_dark, (0x00, 0x78, 0xD7));
            let card_opaque = composite_over(p.card_bg, p.window_bg_solid);
            let surfaces = [p.window_bg_solid, card_opaque, p.sidebar_bg_solid];

            for bg in surfaces {
                assert!(
                    contrast_ratio(p.text_primary, bg) >= 4.5,
                    "text_primary failed is_dark={is_dark}"
                );
                assert!(
                    contrast_ratio(p.text_secondary, bg) >= 4.5,
                    "text_secondary failed is_dark={is_dark}"
                );
                assert!(
                    contrast_ratio(p.text_muted, bg) >= 4.5,
                    "text_muted failed is_dark={is_dark}"
                );
                assert!(
                    contrast_ratio(p.button_border, bg) >= 3.0,
                    "button_border failed is_dark={is_dark}"
                );
                assert!(
                    contrast_ratio(p.pill_border, bg) >= 3.0,
                    "pill_border failed is_dark={is_dark}"
                );
                assert!(
                    contrast_ratio(p.toggle_off_border, bg) >= 3.0,
                    "toggle_off_border failed is_dark={is_dark}"
                );
                assert!(
                    contrast_ratio(p.thumb_border, bg) >= 3.0,
                    "thumb_border failed is_dark={is_dark}"
                );
                assert!(
                    contrast_ratio(p.track_bg, bg) >= 3.0,
                    "track_bg failed is_dark={is_dark}"
                );
            }
        }
    }

    #[test]
    fn extended_interactive_tokens_meet_wcag_aa_across_accents_in_dark_and_light() {
        let accents = [
            (0x00, 0x78, 0xD7), // Windows Blue
            (0x00, 0xCC, 0x6A), // Mint Green
            (0xFF, 0xB9, 0x00), // Gold
            (0xE7, 0x48, 0x56), // Red
            (0xE8, 0x11, 0x23), // Windows Red
            (0x88, 0x17, 0x98), // Purple
            (0xFF, 0xFF, 0x00), // Extreme Yellow
            (0x10, 0x10, 0x10), // Extreme Dark
            (0xF0, 0xF0, 0xF0), // Extreme Light
        ];

        for is_dark in [false, true] {
            for accent in accents {
                let p = build_palette(is_dark, accent);
                let card_opaque = composite_over(p.card_bg, p.window_bg_solid);
                let badge_on_card = composite_over(p.badge_bg, card_opaque);
                assert!(
                    contrast_ratio(p.accent_text, badge_on_card) >= 4.5,
                    "accent_text on badge_on_card failed ({:.2}:1) is_dark={is_dark} accent={accent:?}",
                    contrast_ratio(p.accent_text, badge_on_card)
                );
                let surfaces = [p.window_bg_solid, card_opaque, p.sidebar_bg_solid];

                for bg in surfaces {
                    let hover_bg = composite_over(p.button_hover, bg);
                    let active_bg = composite_over(p.button_active_bg, bg);
                    let danger_bg = composite_over(p.danger_hover_bg, bg);
                    let row_hover = composite_over(p.row_hover_bg, bg);

                    assert!(
                        contrast_ratio(p.button_hover_fg, hover_bg) >= 4.5,
                        "button_hover_fg failed ({:.2}:1) is_dark={is_dark} accent={accent:?}",
                        contrast_ratio(p.button_hover_fg, hover_bg)
                    );
                    assert!(
                        contrast_ratio(p.button_active_fg, active_bg) >= 4.5,
                        "button_active_fg failed ({:.2}:1) is_dark={is_dark} accent={accent:?}",
                        contrast_ratio(p.button_active_fg, active_bg)
                    );
                    assert!(
                        contrast_ratio(p.danger_hover_fg, danger_bg) >= 4.5,
                        "danger_hover_fg failed ({:.2}:1) is_dark={is_dark} accent={accent:?}",
                        contrast_ratio(p.danger_hover_fg, danger_bg)
                    );
                    assert!(
                        contrast_ratio(p.link_hover_fg, bg) >= 4.5,
                        "link_hover_fg on surface failed ({:.2}:1) is_dark={is_dark} accent={accent:?}",
                        contrast_ratio(p.link_hover_fg, bg)
                    );
                    assert!(
                        contrast_ratio(p.link_hover_fg, row_hover) >= 4.5,
                        "link_hover_fg on row_hover failed ({:.2}:1) is_dark={is_dark} accent={accent:?}",
                        contrast_ratio(p.link_hover_fg, row_hover)
                    );
                    assert!(
                        contrast_ratio(p.status_warn_border, bg) >= 3.0,
                        "status_warn_border failed ({:.2}:1) is_dark={is_dark} accent={accent:?}",
                        contrast_ratio(p.status_warn_border, bg)
                    );
                    assert!(
                        contrast_ratio(p.status_err_border, bg) >= 3.0,
                        "status_err_border failed ({:.2}:1) is_dark={is_dark} accent={accent:?}",
                        contrast_ratio(p.status_err_border, bg)
                    );
                    assert!(
                        contrast_ratio(p.hotkey_ring_border, bg) >= 3.0,
                        "hotkey_ring_border failed ({:.2}:1) is_dark={is_dark} accent={accent:?}",
                        contrast_ratio(p.hotkey_ring_border, bg)
                    );
                }
            }
        }
    }

    #[test]
    fn all_four_windows_high_contrast_themes_meet_wcag_aa() {
        // (name, window, window_text, highlight, highlight_text, btn_face, btn_text, gray_text, hotlight)
        let themes = [
            (
                "High Contrast Black",
                rgb(0x00, 0x00, 0x00),
                rgb(0xFF, 0xFF, 0xFF),
                rgb(0x1A, 0xEB, 0xFF),
                rgb(0x00, 0x00, 0x00),
                rgb(0x00, 0x00, 0x00),
                rgb(0xFF, 0xFF, 0xFF),
                rgb(0x3F, 0xF2, 0x3F),
                rgb(0xFF, 0xFF, 0x00),
            ),
            (
                "High Contrast White",
                rgb(0xFF, 0xFF, 0xFF),
                rgb(0x00, 0x00, 0x00),
                rgb(0x37, 0x00, 0x6E),
                rgb(0xFF, 0xFF, 0xFF),
                rgb(0xFF, 0xFF, 0xFF),
                rgb(0x00, 0x00, 0x00),
                rgb(0x60, 0x00, 0x00),
                rgb(0x00, 0x00, 0x9F),
            ),
            (
                "Win11 Aquatic",
                rgb(0x20, 0x20, 0x20),
                rgb(0xFF, 0xFF, 0xFF),
                rgb(0x8E, 0xE3, 0xF0),
                rgb(0x26, 0x3B, 0x50),
                rgb(0x20, 0x20, 0x20),
                rgb(0xFF, 0xFF, 0xFF),
                rgb(0xA6, 0xA6, 0xA6),
                rgb(0x75, 0xE9, 0xFC),
            ),
            (
                "Win11 Desert",
                rgb(0xFF, 0xFA, 0xEF),
                rgb(0x3D, 0x3D, 0x3D),
                rgb(0x90, 0x39, 0x09),
                rgb(0xFF, 0xF5, 0xE3),
                rgb(0xFF, 0xFA, 0xEF),
                rgb(0x20, 0x20, 0x20),
                rgb(0x67, 0x67, 0x67),
                rgb(0x1C, 0x5E, 0x75),
            ),
            (
                "High Contrast #1",
                rgb(0x00, 0x00, 0x00),
                rgb(0xFF, 0xFF, 0x00),
                rgb(0x00, 0x00, 0xFF),
                rgb(0xFF, 0xFF, 0xFF),
                rgb(0x00, 0x00, 0x00),
                rgb(0xFF, 0xFF, 0xFF),
                rgb(0x00, 0xFF, 0x00),
                rgb(0xFF, 0xFF, 0x00),
            ),
            (
                "High Contrast #2",
                rgb(0x00, 0x00, 0x00),
                rgb(0x00, 0xFF, 0x00),
                rgb(0x00, 0x00, 0xFF),
                rgb(0xFF, 0xFF, 0xFF),
                rgb(0x00, 0x00, 0x00),
                rgb(0x00, 0xFF, 0x00),
                rgb(0x00, 0xFF, 0xFF),
                rgb(0xFF, 0xFF, 0x00),
            ),
        ];

        for (name, win, win_txt, hi, hi_txt, btn_f, btn_t, gray, hot) in themes {
            let p = build_high_contrast_palette_from_colors(
                win, win_txt, hi, hi_txt, btn_f, btn_t, gray, hot,
            );
            assert!(p.is_high_contrast, "{name}: must set is_high_contrast");
            // Core text contrast >= 4.5:1
            assert!(
                contrast_ratio(p.text_primary, p.window_bg_solid) >= 4.5,
                "{name}: text_primary"
            );
            assert!(
                contrast_ratio(p.text_secondary, p.window_bg_solid) >= 4.5,
                "{name}: text_secondary"
            );
            assert!(
                contrast_ratio(p.text_muted, p.window_bg_solid) >= 4.5,
                "{name}: text_muted"
            );
            assert!(
                contrast_ratio(p.accent_text, p.window_bg_solid) >= 4.5,
                "{name}: accent_text"
            );
            // Hover/active/danger highlight inversions >= 4.5:1
            assert!(
                contrast_ratio(p.button_hover_fg, p.button_hover) >= 4.5,
                "{name}: button_hover_fg on button_hover"
            );
            assert!(
                contrast_ratio(p.button_active_fg, p.button_active_bg) >= 4.5,
                "{name}: button_active_fg on button_active_bg"
            );
            assert!(
                contrast_ratio(p.danger_hover_fg, p.danger_hover_bg) >= 4.5,
                "{name}: danger_hover_fg on danger_hover_bg"
            );
            assert!(
                contrast_ratio(p.on_accent_fg, p.accent_fill) >= 4.5,
                "{name}: on_accent_fg on accent_fill"
            );
            assert!(
                contrast_ratio(p.link_hover_fg, p.row_hover_bg) >= 4.5,
                "{name}: link_hover_fg on row_hover_bg"
            );
            // Non-text borders >= 3.0:1
            assert!(
                contrast_ratio(p.status_warn_border, p.window_bg_solid) >= 3.0,
                "{name}: status_warn_border"
            );
            assert!(
                contrast_ratio(p.status_err_border, p.window_bg_solid) >= 3.0,
                "{name}: status_err_border"
            );
            assert!(
                contrast_ratio(p.hotkey_ring_border, p.window_bg_solid) >= 3.0,
                "{name}: hotkey_ring_border"
            );
            assert!(
                contrast_ratio(p.accent_fill, p.window_bg_solid) >= 3.0,
                "{name}: accent_fill ({:.2}:1)",
                contrast_ratio(p.accent_fill, p.window_bg_solid)
            );
            assert!(
                contrast_ratio(p.accent_hover, p.window_bg_solid) >= 3.0,
                "{name}: accent_hover ({:.2}:1)",
                contrast_ratio(p.accent_hover, p.window_bg_solid)
            );
        }
    }
}
