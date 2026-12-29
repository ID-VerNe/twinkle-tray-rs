use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollDirection {
    Up,
    Down,
}

/// Converts a Win32 `WM_MOUSEWHEEL` signed delta (`±120` per notch) into a
/// signed brightness step using the configured scroll amount.
pub fn wheel_delta_to_brightness_step(wheel_delta: i16, step: u8) -> i32 {
    if wheel_delta == 0 || step == 0 {
        return 0;
    }
    let notches = (wheel_delta as i32) / 120;
    if notches != 0 {
        notches * (step as i32)
    } else if wheel_delta > 0 {
        step as i32
    } else {
        -(step as i32)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveWindowInfo {
    pub hwnd: isize,
    pub process_id: u32,
    pub class_name: String,
    pub title: String,
}

/// Returns true if the given Win32 window class belongs to the Windows taskbar
/// or system tray overflow area.
pub fn is_tray_window_class(class_name: &str) -> bool {
    matches!(
        class_name,
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
    )
}

/// Returns true if `(x, y)` falls inside the half-open screen rectangle `[left, right) x [top, bottom)`.
pub fn point_in_rect(x: i32, y: i32, left: i32, top: i32, right: i32, bottom: i32) -> bool {
    x >= left && x < right && y >= top && y < bottom
}

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

/// Returns true if screen coordinates `(x, y)` lie over the primary taskbar
/// (`Shell_TrayWnd`) or any secondary monitor taskbar (`Shell_SecondaryTrayWnd`).
pub fn is_point_over_taskbar(x: i32, y: i32) -> bool {
    let primary_class = to_wide_null("Shell_TrayWnd");
    if let Ok(hwnd) = unsafe { FindWindowW(PCWSTR(primary_class.as_ptr()), PCWSTR::null()) } {
        if !hwnd.0.is_null() {
            let mut rect = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok()
                && point_in_rect(x, y, rect.left, rect.top, rect.right, rect.bottom)
            {
                return true;
            }
        }
    }

    let secondary_class = to_wide_null("Shell_SecondaryTrayWnd");
    let mut prev = HWND::default();
    loop {
        let next = unsafe {
            FindWindowExW(
                HWND::default(),
                prev,
                PCWSTR(secondary_class.as_ptr()),
                PCWSTR::null(),
            )
        };
        let Ok(hwnd) = next else {
            break;
        };
        if hwnd.0.is_null() {
            break;
        }
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok()
            && point_in_rect(x, y, rect.left, rect.top, rect.right, rect.bottom)
        {
            return true;
        }
        prev = hwnd;
    }

    false
}

pub fn get_foreground_window_info() -> Option<ActiveWindowInfo> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }

    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }

    let mut class_buf = [0u16; 256];
    let class_len = unsafe { GetClassNameW(hwnd, &mut class_buf) } as usize;
    let class_name = String::from_utf16_lossy(&class_buf[..class_len]);

    let mut title_buf = [0u16; 512];
    let title_len = unsafe { GetWindowTextW(hwnd, &mut title_buf) } as usize;
    let title = String::from_utf16_lossy(&title_buf[..title_len]);

    Some(ActiveWindowInfo {
        hwnd: hwnd.0 as isize,
        process_id: pid,
        class_name,
        title,
    })
}
