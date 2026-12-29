use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId,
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
