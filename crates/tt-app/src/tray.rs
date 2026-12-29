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
}

impl TrayIcon {
    pub fn new(hwnd: HWND, dark_taskbar: bool) -> Self {
        let icon = create_sun_icon(32, dark_taskbar);
        let mut tray = Self {
            hwnd,
            icon,
            added: false,
        };
        tray.add();
        tray
    }

    pub fn update_theme(&mut self, dark_taskbar: bool) {
        let new_icon = create_sun_icon(32, dark_taskbar);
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
