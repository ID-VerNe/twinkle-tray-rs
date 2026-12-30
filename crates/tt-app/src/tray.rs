use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconGetRect, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, NOTIFYICONIDENTIFIER,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos,
    SetForegroundWindow, TrackPopupMenuEx, HICON, ICONINFO, MF_SEPARATOR, MF_STRING,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON,
};

pub const WM_APP_TRAY: u32 = 0x8000 + 1; // WM_APP + 1
pub const TRAY_ICON_ID: u32 = 1;

pub const MENU_TOGGLE_PANEL: usize = 1001;
pub const MENU_REFRESH: usize = 1002;
pub const MENU_SETTINGS: usize = 1003;
pub const MENU_QUIT: usize = 1004;
pub const MENU_SLEEP_MONITORS: usize = 1005;

pub struct TrayMenuLabels {
    pub show_panel: String,
    pub hide_panel: String,
    pub refresh: String,
    pub sleep_monitors: String,
    pub settings: String,
    pub quit: String,
}

impl Default for TrayMenuLabels {
    fn default() -> Self {
        Self {
            show_panel: "Show Brightness Panel".into(),
            hide_panel: "Hide Brightness Panel".into(),
            refresh: "Refresh Monitors".into(),
            sleep_monitors: "Turn Off Displays".into(),
            settings: "Settings...".into(),
            quit: "Quit Twinkle Tray".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TrayDiffState {
    pub tooltip: String,
    pub dark_taskbar: bool,
    pub icon_style: String,
    pub percent: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TrayUpdatePlan {
    pub update_tip: bool,
    pub rebuild_icon: bool,
    pub update_icon: bool,
}

impl TrayUpdatePlan {
    pub(crate) fn any_shell_update(&self) -> bool {
        self.update_tip || self.update_icon
    }

    #[cfg(test)]
    pub(crate) fn notify_flags(&self) -> u32 {
        let mut flags = 0u32;
        if self.update_tip {
            flags |= NIF_TIP.0;
        }
        if self.update_icon {
            flags |= NIF_ICON.0;
        }
        flags
    }
}

impl TrayDiffState {
    pub(crate) fn new(initial_tooltip: &str, dark_taskbar: bool) -> Self {
        Self {
            tooltip: initial_tooltip.to_string(),
            dark_taskbar,
            icon_style: "sun".to_string(),
            percent: None,
        }
    }

    /// Computes what changed relative to the last rendered/sent state and updates
    /// the cached fields to the new target state.
    pub(crate) fn plan_update(
        &mut self,
        tooltip: &str,
        style: &str,
        percent: Option<u8>,
        dark_taskbar: bool,
    ) -> TrayUpdatePlan {
        let update_tip = self.tooltip != tooltip;
        let icon_changed = if style == "percent" {
            self.icon_style != style || self.dark_taskbar != dark_taskbar || self.percent != percent
        } else {
            self.icon_style != style || self.dark_taskbar != dark_taskbar
        };

        if update_tip {
            self.tooltip = tooltip.to_string();
        }
        self.icon_style = style.to_string();
        self.percent = percent;
        self.dark_taskbar = dark_taskbar;

        TrayUpdatePlan {
            update_tip,
            rebuild_icon: icon_changed,
            update_icon: icon_changed,
        }
    }
}

pub struct TrayIcon {
    hwnd: HWND,
    icon: HICON,
    added: bool,
    state: TrayDiffState,
}

impl TrayIcon {
    pub fn new(hwnd: HWND, dark_taskbar: bool, initial_tooltip: &str) -> Self {
        let icon = create_sun_icon(32, dark_taskbar);
        let mut tray = Self {
            hwnd,
            icon,
            added: false,
            state: TrayDiffState::new(initial_tooltip, dark_taskbar),
        };
        tray.add();
        tray
    }

    /// Re-registers the tray icon after Explorer restarts (`TaskbarCreated`),
    /// preserving the latest tooltip and icon.
    pub fn readd(&mut self) {
        self.added = false;
        self.add();
    }

    /// Queries the current screen bounding rectangle of this tray icon via
    /// `Shell_NotifyIconGetRect`. Returns `None` if the icon is hidden in the
    /// overflow flyout or the shell query fails.
    pub fn get_rect(&self) -> Option<tt_platform::TaskbarRect> {
        if !self.added {
            return None;
        }
        let ident = NOTIFYICONIDENTIFIER {
            cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_ICON_ID,
            ..Default::default()
        };
        let rect: RECT = unsafe { Shell_NotifyIconGetRect(&ident) }.ok()?;
        if rect.right > rect.left && rect.bottom > rect.top {
            Some(tt_platform::TaskbarRect {
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            })
        } else {
            None
        }
    }

    /// Updates only the taskbar theme (e.g. light/dark taskbar switch), flushing immediately
    /// via the same dirty-checked single-RPC path.
    pub fn update_theme(&mut self, dark_taskbar: bool) {
        let tip = self.state.tooltip.clone();
        let style = self.state.icon_style.clone();
        let percent = self.state.percent;
        self.update(&tip, &style, percent, dark_taskbar);
    }

    /// Dirty-checked single-RPC tray update for tooltip, icon style, percent, and taskbar theme.
    ///
    /// Skips GDI icon rebuilds when `style != "percent"` and `style`/`dark_taskbar` are unchanged,
    /// and emits at most one `Shell_NotifyIconW(NIM_MODIFY, &nid)` call (or zero when unchanged).
    pub fn update(&mut self, tooltip: &str, style: &str, percent: Option<u8>, dark_taskbar: bool) {
        let plan = self
            .state
            .plan_update(tooltip, style, percent, dark_taskbar);
        if !plan.any_shell_update() {
            return;
        }

        let mut icon_ready = false;
        if plan.rebuild_icon {
            icon_ready = self.rebuild_icon();
        }

        if !self.added {
            return;
        }

        let send_icon = plan.update_icon && icon_ready;
        let mut flags = windows::Win32::UI::Shell::NOTIFY_ICON_DATA_FLAGS(0);
        if plan.update_tip {
            flags |= NIF_TIP;
        }
        if send_icon {
            flags |= NIF_ICON;
        }
        if flags.0 == 0 {
            return;
        }

        let mut nid = self.base_data();
        nid.uFlags = flags;
        if plan.update_tip {
            write_tray_tip(&mut nid.szTip, &self.state.tooltip);
        }
        if send_icon {
            nid.hIcon = self.icon;
        }
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    fn rebuild_icon(&mut self) -> bool {
        let new_icon = if self.state.icon_style == "percent" {
            if let Some(p) = self.state.percent {
                create_percent_icon(32, self.state.dark_taskbar, p)
            } else {
                create_sun_icon(32, self.state.dark_taskbar)
            }
        } else {
            create_sun_icon(32, self.state.dark_taskbar)
        };
        if !new_icon.is_invalid() {
            if !self.icon.is_invalid() {
                unsafe {
                    let _ = DestroyIcon(self.icon);
                }
            }
            self.icon = new_icon;
            true
        } else {
            false
        }
    }

    pub fn show_context_menu(&self, panel_visible: bool, labels: &TrayMenuLabels) {
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let to_wide = |s: &str| -> Vec<u16> {
                let mut v: Vec<u16> = s.encode_utf16().collect();
                v.push(0);
                v
            };
            let toggle_w = to_wide(if panel_visible {
                &labels.hide_panel
            } else {
                &labels.show_panel
            });
            let refresh_w = to_wide(&labels.refresh);
            let sleep_w = to_wide(&labels.sleep_monitors);
            let settings_w = to_wide(&labels.settings);
            let quit_w = to_wide(&labels.quit);

            let _ = AppendMenuW(
                menu,
                MF_STRING,
                MENU_TOGGLE_PANEL,
                PCWSTR(toggle_w.as_ptr()),
            );
            let _ = AppendMenuW(menu, MF_STRING, MENU_REFRESH, PCWSTR(refresh_w.as_ptr()));
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                MENU_SLEEP_MONITORS,
                PCWSTR(sleep_w.as_ptr()),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(menu, MF_STRING, MENU_SETTINGS, PCWSTR(settings_w.as_ptr()));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, PCWSTR(quit_w.as_ptr()));

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = TrackPopupMenuEx(
                menu,
                (TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN).0,
                pt.x,
                pt.y,
                self.hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
        }
    }

    fn add(&mut self) {
        let mut nid = self.base_data();
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_APP_TRAY;
        nid.hIcon = self.icon;
        write_tray_tip(&mut nid.szTip, &self.state.tooltip);
        unsafe {
            for attempt in 0..3 {
                if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                    self.added = true;
                    return;
                }
                if Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() {
                    self.added = true;
                    return;
                }
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
            self.added = false;
        }
    }

    fn base_data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_ICON_ID,
            ..Default::default()
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        if self.added {
            let nid = self.base_data();
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.added = false;
        }
        if !self.icon.is_invalid() {
            unsafe {
                let _ = DestroyIcon(self.icon);
            }
        }
    }
}

/// Procedurally renders a crisp anti-aliased sun/brightness icon matching the taskbar theme.
fn create_sun_icon(size: i32, dark_taskbar: bool) -> HICON {
    let w = size as usize;
    let h = size as usize;
    let mut bgra = vec![0u8; w * h * 4];

    let (cr, cg, cb): (f32, f32, f32) = if dark_taskbar {
        (248.0, 248.0, 248.0)
    } else {
        (28.0, 28.0, 28.0)
    };

    let center = (size as f32 - 1.0) * 0.5;
    let ring_r = size as f32 * 0.21;
    let ring_half_w = size as f32 * 0.048;
    let ray_inner = size as f32 * 0.34;
    let ray_outer = size as f32 * 0.46;
    let ray_half_w = size as f32 * 0.042;

    for y in 0..h {
        for x in 0..w {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();

            // Center circle ring
            let ring_alpha = (1.0 - ((dist - ring_r).abs() - ring_half_w).max(0.0)).clamp(0.0, 1.0);
            // Soft subtle inner core glow
            let core_alpha = ((ring_r - dist) * 0.35).clamp(0.0, 0.22);

            // 8 evenly spaced sun rays
            let mut ray_alpha = 0.0f32;
            for i in 0..8 {
                let angle = (i as f32) * std::f32::consts::FRAC_PI_4;
                let cos = angle.cos();
                let sin = angle.sin();
                let along = dx * cos + dy * sin;
                let perp = (-dx * sin + dy * cos).abs();
                if along >= ray_inner - 1.0 && along <= ray_outer + 1.0 {
                    let end_dist = if along < ray_inner {
                        ray_inner - along
                    } else if along > ray_outer {
                        along - ray_outer
                    } else {
                        0.0
                    };
                    let d = (end_dist * end_dist + (perp - ray_half_w).max(0.0).powi(2)).sqrt();
                    ray_alpha = ray_alpha.max((1.0 - d).clamp(0.0, 1.0));
                }
            }

            let alpha = ring_alpha.max(core_alpha).max(ray_alpha).clamp(0.0, 1.0);
            let idx = (y * w + x) * 4;
            // Premultiplied BGRA
            bgra[idx] = (cb * alpha) as u8;
            bgra[idx + 1] = (cg * alpha) as u8;
            bgra[idx + 2] = (cr * alpha) as u8;
            bgra[idx + 3] = (255.0 * alpha) as u8;
        }
    }

    create_hicon_from_bgra(size, &bgra)
}

/// Pure BGRA rasterizer for the numeric brightness percentage (`0..=100`) tray icon.
///
/// Uses a condensed `scale = 2` layout with 1px digit gaps for 3-digit `"100"` so all
/// three `4x7` glyphs fit cleanly inside the 32x32 canvas above the underline bar.
pub(crate) fn render_percent_icon_bgra(size: i32, dark_taskbar: bool, percent: u8) -> Vec<u8> {
    let w = size.max(1) as usize;
    let h = size.max(1) as usize;
    let mut bgra = vec![0u8; w * h * 4];

    let (cr, cg, cb): (u8, u8, u8) = if dark_taskbar {
        (248, 248, 248)
    } else {
        (24, 24, 24)
    };

    let mut plot = |x: i32, y: i32, a: f32| {
        if x < 0 || y < 0 || x >= size || y >= size {
            return;
        }
        let idx = (y as usize * w + x as usize) * 4;
        let cur_a = bgra[idx + 3] as f32 / 255.0;
        let next_a = cur_a.max(a.clamp(0.0, 1.0));
        bgra[idx] = (cb as f32 * next_a) as u8;
        bgra[idx + 1] = (cg as f32 * next_a) as u8;
        bgra[idx + 2] = (cr as f32 * next_a) as u8;
        bgra[idx + 3] = (255.0 * next_a) as u8;
    };

    let clamped = percent.min(100);
    let text = format!("{clamped}");
    let digits: Vec<char> = text.chars().collect();
    let (scale, gap): (i32, i32) = if digits.len() >= 3 {
        (2, 1)
    } else if digits.len() == 2 {
        (3, 2)
    } else {
        (3, 0)
    };
    let glyph_w = 4 * scale;
    let glyph_h = 7 * scale;
    let total_w = (digits.len() as i32) * glyph_w + ((digits.len() as i32 - 1) * gap);
    let start_x = (size - total_w) / 2;
    let start_y = (size - glyph_h) / 2;

    for (di, ch) in digits.iter().enumerate() {
        let bits = glyph_4x7(*ch);
        let gx = start_x + (di as i32) * (glyph_w + gap);
        for (row, &mask) in bits.iter().enumerate() {
            for col in 0..4 {
                if (mask & (1 << (3 - col))) != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            plot(
                                gx + col * scale + sx,
                                start_y + row as i32 * scale + sy,
                                1.0,
                            );
                        }
                    }
                }
            }
        }
    }

    // Subtle brightness underline bar along bottom edge
    let bar_max_w = size - 4;
    let bar_w = ((clamped as i32) * bar_max_w) / 100;
    for y in (size - 4)..(size - 2) {
        for x in 2..(2 + bar_max_w) {
            let a = if x < 2 + bar_w { 0.95 } else { 0.25 };
            plot(x, y, a);
        }
    }

    bgra
}

/// Renders a crisp numeric brightness percentage (0..=100) directly inside a 32x32 taskbar icon.
fn create_percent_icon(size: i32, dark_taskbar: bool, percent: u8) -> HICON {
    let bgra = render_percent_icon_bgra(size, dark_taskbar, percent);
    create_hicon_from_bgra(size, &bgra)
}

fn write_tray_tip(dst: &mut [u16], text: &str) {
    dst.fill(0);
    if dst.is_empty() {
        return;
    }
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let copy_len = utf16.len().min(dst.len() - 1);
    dst[..copy_len].copy_from_slice(&utf16[..copy_len]);
}

fn glyph_4x7(ch: char) -> [u8; 7] {
    match ch {
        '0' => [0b0110, 0b1001, 0b1001, 0b1001, 0b1001, 0b1001, 0b0110],
        '1' => [0b0010, 0b0110, 0b0010, 0b0010, 0b0010, 0b0010, 0b0111],
        '2' => [0b0110, 0b1001, 0b0001, 0b0010, 0b0100, 0b1000, 0b1111],
        '3' => [0b0110, 0b1001, 0b0001, 0b0110, 0b0001, 0b1001, 0b0110],
        '4' => [0b0001, 0b0011, 0b0101, 0b1001, 0b1111, 0b0001, 0b0001],
        '5' => [0b1111, 0b1000, 0b1110, 0b0001, 0b0001, 0b1001, 0b0110],
        '6' => [0b0110, 0b1000, 0b1110, 0b1001, 0b1001, 0b1001, 0b0110],
        '7' => [0b1111, 0b0001, 0b0010, 0b0010, 0b0100, 0b0100, 0b0100],
        '8' => [0b0110, 0b1001, 0b1001, 0b0110, 0b1001, 0b1001, 0b0110],
        '9' => [0b0110, 0b1001, 0b1001, 0b0111, 0b0001, 0b0010, 0b0100],
        _ => [0; 7],
    }
}

fn create_hicon_from_bgra(size: i32, bgra: &[u8]) -> HICON {
    let w = size as usize;
    let h = size as usize;
    unsafe {
        let color_bmp = CreateBitmap(size, size, 1, 32, Some(bgra.as_ptr().cast()));
        let mask_bytes = vec![0u8; w * h / 8];
        let mask_bmp = CreateBitmap(size, size, 1, 1, Some(mask_bytes.as_ptr().cast()));
        let icon_info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let icon = CreateIconIndirect(&icon_info).unwrap_or_default();
        let _ = DeleteObject(color_bmp);
        let _ = DeleteObject(mask_bmp);
        icon
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opaque_pixel_bounds(
        size: usize,
        bgra: &[u8],
        max_y: usize,
    ) -> Option<(usize, usize, usize, usize)> {
        let mut min_x = usize::MAX;
        let mut max_x = 0usize;
        let mut min_y = usize::MAX;
        let mut hi_y = 0usize;
        for y in 0..max_y.min(size) {
            for x in 0..size {
                let a = bgra[(y * size + x) * 4 + 3];
                if a > 0 {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    hi_y = hi_y.max(y);
                }
            }
        }
        if min_x <= max_x && min_y <= hi_y {
            Some((min_x, min_y, max_x, hi_y))
        } else {
            None
        }
    }

    #[test]
    fn percent_icon_bgra_renders_0_50_99_100_within_bounds_and_distinguishes_99_vs_100() {
        let size = 32usize;
        for pct in [0u8, 50, 99, 100] {
            let buf = render_percent_icon_bgra(size as i32, true, pct);
            assert_eq!(buf.len(), size * size * 4);
            // Digits must render inside [0, 32) x [0, 28) above the bottom underline bar.
            let (min_x, min_y, max_x, max_y) =
                opaque_pixel_bounds(size, &buf, size - 4).expect("digits should draw pixels");
            assert!(
                min_x >= 1 && max_x < size - 1,
                "pct={pct}: x=({min_x}..={max_x})"
            );
            assert!(
                min_y >= 1 && max_y < size - 4,
                "pct={pct}: y=({min_y}..={max_y})"
            );
        }

        let buf99 = render_percent_icon_bgra(size as i32, true, 99);
        let buf100 = render_percent_icon_bgra(size as i32, true, 100);
        // Compare digit area specifically (above the underline bar) so we prove "100" != "99".
        let digit_bytes = (size - 4) * size * 4;
        assert_ne!(
            &buf99[..digit_bytes],
            &buf100[..digit_bytes],
            "100% icon must render '100' rather than substituting '99'"
        );
    }

    #[test]
    fn tray_diff_state_skips_unchanged_and_sun_percent_rebuilds_and_combines_flags() {
        let mut st = TrayDiffState::new("Twinkle Tray", true);

        // Identical tooltip + sun style + dark taskbar => zero shell updates.
        let p0 = st.plan_update("Twinkle Tray", "sun", Some(50), true);
        assert!(!p0.any_shell_update());
        assert!(!p0.rebuild_icon);
        assert_eq!(p0.notify_flags(), 0);

        // Changing brightness in "sun" style updates only tooltip (zero icon rebuilds!).
        let p1 = st.plan_update("Display 1: 60%", "sun", Some(60), true);
        assert!(p1.update_tip);
        assert!(!p1.rebuild_icon);
        assert!(!p1.update_icon);
        assert_eq!(p1.notify_flags(), NIF_TIP.0);

        // Repeating the exact same sun state => zero shell updates.
        let p2 = st.plan_update("Display 1: 60%", "sun", Some(60), true);
        assert!(!p2.any_shell_update());
        assert_eq!(p2.notify_flags(), 0);

        // Switching to "percent" style AND changing tooltip => single combined NIF_TIP | NIF_ICON.
        let p3 = st.plan_update("Display 1: 99%", "percent", Some(99), true);
        assert!(p3.update_tip);
        assert!(p3.rebuild_icon);
        assert!(p3.update_icon);
        assert_eq!(p3.notify_flags(), NIF_TIP.0 | NIF_ICON.0);

        // In "percent" style, 99 -> 100 marks icon dirty as well as tooltip.
        let p4 = st.plan_update("Display 1: 100%", "percent", Some(100), true);
        assert!(p4.update_tip);
        assert!(p4.rebuild_icon);
        assert!(p4.update_icon);
        assert_eq!(p4.notify_flags(), NIF_TIP.0 | NIF_ICON.0);

        // Theme change alone rebuilds icon without resending tooltip.
        let p5 = st.plan_update("Display 1: 100%", "percent", Some(100), false);
        assert!(!p5.update_tip);
        assert!(p5.rebuild_icon);
        assert!(p5.update_icon);
        assert_eq!(p5.notify_flags(), NIF_ICON.0);
    }
}
