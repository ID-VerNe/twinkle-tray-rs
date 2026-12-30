use std::sync::RwLock;

use tt_core::to_wide_null;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, FindWindowW, GetWindowRect};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskbarRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl TaskbarRect {
    #[inline]
    pub const fn contains(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
}

/// Thread-safe in-memory cache of Windows taskbar screen rectangles (`Shell_TrayWnd` and
/// `Shell_SecondaryTrayWnd`).
///
/// The low-level mouse hook (`WH_MOUSE_LL`) queries [`TaskbarRectCache::contains_point`]
/// without calling `FindWindowW`, `FindWindowExW`, or `GetWindowRect`. Callers refresh
/// the cache on startup, `WM_DISPLAYCHANGE`, `WM_SETTINGCHANGE`, and monitor changes.
#[derive(Debug, Default)]
pub struct TaskbarRectCache {
    rects: RwLock<Vec<TaskbarRect>>,
}

impl TaskbarRectCache {
    pub const fn new() -> Self {
        Self {
            rects: RwLock::new(Vec::new()),
        }
    }

    /// Replaces the cached taskbar rectangles in memory.
    pub fn set_rects(&self, rects: Vec<TaskbarRect>) {
        if let Ok(mut guard) = self.rects.write() {
            *guard = rects;
        }
    }

    /// Queries the OS for current taskbar rectangles outside the lock, then atomically
    /// swaps the in-memory rectangle list.
    pub fn refresh(&self) {
        let rects = query_taskbar_rects();
        self.set_rects(rects);
    }

    /// Returns `true` if screen coordinates `(x, y)` lie inside any cached taskbar rectangle.
    pub fn contains_point(&self, x: i32, y: i32) -> bool {
        let Ok(guard) = self.rects.read() else {
            return false;
        };
        guard.iter().any(|r| r.contains(x, y))
    }

    /// Returns a snapshot of the currently cached taskbar rectangles.
    pub fn snapshot(&self) -> Vec<TaskbarRect> {
        self.rects
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

/// Thread-safe in-memory cache of the Twinkle Tray system tray icon screen rectangle.
///
/// Used by the low-level mouse hook when `TaskbarScrollMode::TrayIconOnly` is active.
/// A missing or empty rectangle (e.g. when the icon is inside the overflow flyout) is
/// treated as non-matching and never falls back to the full taskbar.
#[derive(Debug, Default)]
pub struct TrayIconRectCache {
    rect: RwLock<Option<TaskbarRect>>,
}

impl TrayIconRectCache {
    pub const fn new() -> Self {
        Self {
            rect: RwLock::new(None),
        }
    }

    /// Replaces the cached tray icon rectangle (`None` clears the cache).
    /// Empty or inverted rectangles are treated as `None`.
    pub fn set_rect(&self, rect: Option<TaskbarRect>) {
        let valid = rect.filter(|r| r.right > r.left && r.bottom > r.top);
        if let Ok(mut guard) = self.rect.write() {
            *guard = valid;
        }
    }

    /// Returns `true` if `(x, y)` falls inside the cached tray icon rectangle.
    /// Returns `false` when no valid tray icon rectangle is cached.
    pub fn contains_point(&self, x: i32, y: i32) -> bool {
        let Ok(guard) = self.rect.read() else {
            return false;
        };
        guard.is_some_and(|r| r.contains(x, y))
    }

    /// Returns a snapshot of the cached tray icon rectangle, if valid.
    pub fn snapshot(&self) -> Option<TaskbarRect> {
        self.rect.read().ok().and_then(|guard| *guard)
    }
}

/// Computes the signed brightness step for a taskbar wheel event, applying
/// `scroll_amount` (clamped to at least 1) and optional scroll direction inversion.
pub fn compute_taskbar_wheel_step(wheel_delta: i32, scroll_amount: u8, invert_scroll: bool) -> i32 {
    if wheel_delta == 0 {
        return 0;
    }
    let sign = if wheel_delta > 0 { 1 } else { -1 };
    let dir = if invert_scroll { -sign } else { sign };
    scroll_amount.max(1) as i32 * dir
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

/// Queries the current screen rectangles of the primary taskbar (`Shell_TrayWnd`)
/// and all secondary monitor taskbars (`Shell_SecondaryTrayWnd`).
pub fn query_taskbar_rects() -> Vec<TaskbarRect> {
    let mut rects = Vec::new();

    let primary_class = to_wide_null("Shell_TrayWnd");
    if let Ok(hwnd) = unsafe { FindWindowW(PCWSTR(primary_class.as_ptr()), PCWSTR::null()) } {
        if !hwnd.0.is_null() {
            let mut rect = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
                rects.push(TaskbarRect {
                    left: rect.left,
                    top: rect.top,
                    right: rect.right,
                    bottom: rect.bottom,
                });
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
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
            rects.push(TaskbarRect {
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            });
        }
        prev = hwnd;
    }

    rects
}

/// Returns true if screen coordinates `(x, y)` lie over the primary taskbar
/// (`Shell_TrayWnd`) or any secondary monitor taskbar (`Shell_SecondaryTrayWnd`).
pub fn is_point_over_taskbar(x: i32, y: i32) -> bool {
    query_taskbar_rects()
        .into_iter()
        .any(|r| point_in_rect(x, y, r.left, r.top, r.right, r.bottom))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taskbar_rect_cache_hit_tests_primary_and_secondary_with_half_open_bounds() {
        let cache = TaskbarRectCache::new();
        assert!(!cache.contains_point(500, 1060));

        cache.set_rects(vec![
            TaskbarRect {
                left: 0,
                top: 1040,
                right: 1920,
                bottom: 1080,
            },
            TaskbarRect {
                left: 1920,
                top: 1040,
                right: 3840,
                bottom: 1080,
            },
        ]);

        // Inside primary and secondary taskbars
        assert!(cache.contains_point(0, 1040));
        assert!(cache.contains_point(960, 1060));
        assert!(cache.contains_point(1920, 1040));
        assert!(cache.contains_point(3839, 1079));

        // Half-open right/bottom edges and outside coordinates
        assert!(!cache.contains_point(3840, 1060));
        assert!(!cache.contains_point(960, 1080));
        assert!(!cache.contains_point(960, 1039));
        assert!(!cache.contains_point(-1, 1060));

        // Replacing cache updates hit-test geometry immediately (e.g. taskbar moved to top)
        cache.set_rects(vec![TaskbarRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 40,
        }]);
        assert!(cache.contains_point(500, 20));
        assert!(!cache.contains_point(500, 1060));
        assert_eq!(cache.snapshot().len(), 1);
    }

    #[test]
    fn tray_icon_rect_cache_rejects_missing_or_empty_rects_and_hit_tests_bounds() {
        let cache = TrayIconRectCache::new();
        assert!(!cache.contains_point(1800, 1060));
        assert_eq!(cache.snapshot(), None);

        // Empty or inverted rects are discarded so overflow flyout never matches.
        cache.set_rect(Some(TaskbarRect {
            left: 1800,
            top: 1040,
            right: 1800,
            bottom: 1080,
        }));
        assert_eq!(cache.snapshot(), None);
        assert!(!cache.contains_point(1800, 1060));

        cache.set_rect(Some(TaskbarRect {
            left: 1800,
            top: 1044,
            right: 1824,
            bottom: 1076,
        }));
        assert!(cache.contains_point(1800, 1044));
        assert!(cache.contains_point(1823, 1075));
        assert!(!cache.contains_point(1824, 1060));
        assert!(!cache.contains_point(1799, 1060));

        cache.set_rect(None);
        assert!(!cache.contains_point(1810, 1060));
    }

    #[test]
    fn compute_taskbar_wheel_step_respects_invert_scroll_and_minimum_step() {
        assert_eq!(compute_taskbar_wheel_step(0, 5, false), 0);
        assert_eq!(compute_taskbar_wheel_step(120, 5, false), 5);
        assert_eq!(compute_taskbar_wheel_step(-120, 5, false), -5);
        assert_eq!(compute_taskbar_wheel_step(120, 5, true), -5);
        assert_eq!(compute_taskbar_wheel_step(-120, 5, true), 5);
        assert_eq!(compute_taskbar_wheel_step(120, 0, false), 1);
        assert_eq!(compute_taskbar_wheel_step(120, 0, true), -1);
    }
}
