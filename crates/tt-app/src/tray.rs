use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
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

pub struct TrayIcon {
    hwnd: HWND,
    icon: HICON,
    added: bool,
    dark_taskbar: bool,
    icon_style: String,
    percent: Option<u8>,
}

impl TrayIcon {
    pub fn new(hwnd: HWND, dark_taskbar: bool) -> Self {
        let icon = create_sun_icon(32, dark_taskbar);
        let mut tray = Self {
            hwnd,
            icon,
            added: false,
            dark_taskbar,
            icon_style: "sun".to_string(),
            percent: None,
        };
        tray.add();
        tray
    }

    pub fn update_theme(&mut self, dark_taskbar: bool) {
        if self.dark_taskbar == dark_taskbar {
            return;
        }
        self.dark_taskbar = dark_taskbar;
        self.rebuild_icon();
    }

    pub fn update_style_and_percent(&mut self, style: &str, percent: Option<u8>) {
        let changed = self.icon_style != style || self.percent != percent;
        if !changed {
            return;
        }
        self.icon_style = style.to_string();
        self.percent = percent;
        self.rebuild_icon();
    }

    fn rebuild_icon(&mut self) {
        let new_icon = if self.icon_style == "percent" {
            if let Some(p) = self.percent {
                create_percent_icon(32, self.dark_taskbar, p)
            } else {
                create_sun_icon(32, self.dark_taskbar)
            }
        } else {
            create_sun_icon(32, self.dark_taskbar)
        };
        if !new_icon.is_invalid() {
            if !self.icon.is_invalid() {
                unsafe {
                    let _ = DestroyIcon(self.icon);
                }
            }
            self.icon = new_icon;
            if self.added {
                let mut nid = self.base_data();
                nid.uFlags = NIF_ICON;
                nid.hIcon = self.icon;
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
                }
            }
        }
    }

    pub fn update_tooltip(&mut self, text: &str) {
        if !self.added {
            return;
        }
        let mut nid = self.base_data();
        nid.uFlags = NIF_TIP;
        let utf16: Vec<u16> = text.encode_utf16().collect();
        let copy_len = utf16.len().min(nid.szTip.len() - 1);
        nid.szTip[..copy_len].copy_from_slice(&utf16[..copy_len]);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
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
        let tip = "Twinkle Tray (Native Rust)";
        let utf16: Vec<u16> = tip.encode_utf16().collect();
        let copy_len = utf16.len().min(nid.szTip.len() - 1);
        nid.szTip[..copy_len].copy_from_slice(&utf16[..copy_len]);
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
        let mut nid = NOTIFYICONDATAW::default();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = self.hwnd;
        nid.uID = TRAY_ICON_ID;
        nid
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

/// Renders a crisp numeric brightness percentage (0..=100) directly inside a 32x32 taskbar icon.
fn create_percent_icon(size: i32, dark_taskbar: bool, percent: u8) -> HICON {
    let w = size as usize;
    let h = size as usize;
    let mut bgra = vec![0u8; w * h * 4];

    let (cr, cg, cb): (u8, u8, u8) = if dark_taskbar {
        (248, 248, 248)
    } else {
        (24, 24, 24)
    };

    // Subtle rounded badge border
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

    // 4x7 crisp bitmap digits scaled 2x or 3x to fill 32x32 legibly
    let text = if percent >= 100 {
        "99".to_string() // 2-digit fit for max legibility at 16px tray size
    } else {
        format!("{percent}")
    };
    let digits: Vec<char> = text.chars().collect();
    let scale: i32 = if digits.len() == 1 { 3 } else { 3 };
    let glyph_w = 4 * scale;
    let glyph_h = 7 * scale;
    let gap = if digits.len() == 2 { 2 } else { 0 };
    let total_w = (digits.len() as i32) * glyph_w + ((digits.len() as i32 - 1) * gap);
    let start_x = (size - total_w) / 2;
    let start_y = (size - glyph_h) / 2;

    for (di, ch) in digits.iter().enumerate() {
        let bits = glyph_4x7(*ch);
        let gx = start_x + (di as i32) * (glyph_w + gap);
        for row in 0..7 {
            let mask = bits[row];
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
    let bar_w = ((percent.min(100) as i32) * bar_max_w) / 100;
    for y in (size - 4)..(size - 2) {
        for x in 2..(2 + bar_max_w) {
            let a = if x < 2 + bar_w { 0.95 } else { 0.25 };
            plot(x, y, a);
        }
    }

    create_hicon_from_bgra(size, &bgra)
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
