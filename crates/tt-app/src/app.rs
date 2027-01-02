use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use accesskit::{Action, ActionData, NodeId};
use accesskit_windows::{Adapter as A11yAdapter, QueuedEvents as A11yQueuedEvents};
use tt_automation::light_sensor::{
    evaluate_light_sensor_curve, LightSensorWorker, LuxSmoother, SensorError, SensorKind,
};
use tt_automation::power::{
    decode_device_change, decode_power_broadcast, decode_session_change, query_fullscreen_active,
    query_idle_duration_ms, query_power_status, query_windows_location, DeviceNotificationGuard,
    IdleDimmingAction, IdleDimmingController, LidState, LifecycleEvent, LifecycleState,
    MediaPlaybackMonitor, PowerEvent, PowerNotificationGuard, PowerSource,
    SessionNotificationGuard,
};
use tt_automation::scheduler::{
    arbitrate_automation_target, compute_transition_step, AdjustmentEvent, AdjustmentSpeed,
    ArbitrationMode, LerpResult, LocalTimeSnapshot, ScheduledAction, SchedulerConfig, TickOptions,
    TimeScheduler,
};
use tt_automation::suncalc::{date_to_unix_ms, unix_ms_to_date};
use tt_core::{
    apply_linked_delta_with_anchor, apply_linked_delta_with_settings, average_tray_brightness,
    default_logger, default_settings_path, drag_slot_to_target_index, effective_level,
    format_tray_tooltip, format_utc_timestamp, hardware_to_ui_brightness,
    is_controllable_brightness_monitor, is_vcp_code_allowed, known_display_key,
    load_known_displays, load_settings_checked, lookup_known_brightness, move_monitor_to_index,
    percent_to_sdr_nits, raw_to_percent_range, resolve_extended_minimum_breakpoint, resolve_remap,
    save_settings, set_monitor_remap, sort_monitors_by_spatial_position,
    sort_monitors_for_settings, ui_to_hardware_targets,
    update_display_order_preserving_disconnected, uses_gamma_main_slider, uses_sdr_slider,
    AdjustmentTimeRule, AppSettings, AutomationPriority, BackdropMode, BrightnessChannel,
    DdcQuarantine, DdcSentinel, HotkeyBinding, KnownDisplaysWriter, MonitorInfo, OverlayStyle,
    ScheduleTransitionSpeed, SettingsWriter, StoragePaths, TaskbarScrollMode, ThemeMode,
    TrayMiddleClickAction, WorkerConfig, EXTENDED_MINIMUM_BREAKPOINT_MAX,
};
use tt_i18n::Catalog;
use tt_platform::autolaunch;
use tt_platform::cli::{BrightnessOp, CliArgs};
use tt_platform::hotkey::{
    apply_offset, format_accelerator, is_modifier_vk, modifiers_for_action, parse_accelerator,
    register_hotkey, unregister_hotkey, HotkeyCombo, HotkeyCycleState, MOD_ALT as HK_MOD_ALT,
    MOD_CONTROL as HK_MOD_CONTROL, MOD_SHIFT as HK_MOD_SHIFT, MOD_WIN as HK_MOD_WIN,
};
use tt_platform::pipe::{NamedPipeServer, PipeRequest};
use tt_platform::single_instance::decode_copydata;
use tt_platform::udp::UdpCommandServer;
use tt_platform::window::{compute_taskbar_wheel_step, TaskbarRectCache, TrayIconRectCache};
use tt_updater::{
    check_for_updates, download_and_verify, select_portable_asset, write_apply_script,
    UpdateManifest, UpdateStatus, DEFAULT_FEED_URL,
};
use windows::core::{w, BSTR, PCWSTR};
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SYSTEMTIME, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1HwndRenderTarget, ID2D1RenderTarget, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, EndPaint, FillRect, GetMonitorInfoW,
    InvalidateRect, MonitorFromPoint, MonitorFromWindow, ScreenToClient, SetBkColor, SetBkMode,
    SetTextColor, ValidateRect, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, FF_DONTCARE, FW_NORMAL, HBRUSH, HDC, HFONT, MONITORINFO, MONITORINFOEXW,
    MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, OPAQUE, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::Time::SystemTimeToTzSpecificLocalTime;
use windows::Win32::UI::Accessibility::{
    NotificationKind_Other, NotificationProcessing_ImportantMostRecent, NotifyWinEvent,
    UiaClientsAreListening, UiaHostProviderFromHwnd, UiaRaiseNotificationEvent,
};
use windows::Win32::UI::Controls::{EM_SETLIMITTEXT, EM_SETSEL};
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent,
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, TME_LEAVE, TRACKMOUSEEVENT, VK_CONTROL, VK_DOWN,
    VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT,
    VK_RWIN, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetClientRect, GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowLongPtrW,
    GetWindowRect, GetWindowTextW, IsDialogMessageW, IsWindowVisible, KillTimer, LoadCursorW,
    LoadIconW, PeekMessageW, PostMessageW, PostQuitMessage, PostThreadMessageW, RegisterClassExW,
    RegisterWindowMessageW, SendMessageW, SendNotifyMessageW, SetCursor, SetForegroundWindow,
    SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowTextW,
    SetWindowsHookExW, ShowWindow, TranslateMessage, UnhookWindowsHookEx, BS_DEFPUSHBUTTON,
    CHILDID_SELF, CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, ES_AUTOHSCROLL,
    EVENT_OBJECT_LIVEREGIONCHANGED, GWLP_USERDATA, HTCLIENT, HWND_BROADCAST, HWND_TOPMOST,
    IDC_ARROW, IDC_HAND, IDC_SIZEALL, LWA_ALPHA, MINMAXINFO, MSG, MSLLHOOKSTRUCT, OBJID_CLIENT,
    PM_NOREMOVE, SC_MONITORPOWER, SPI_SETHIGHCONTRAST, SPI_SETWORKAREA, SWP_NOACTIVATE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE, SW_SHOWNORMAL, WA_INACTIVE,
    WH_MOUSE_LL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_CANCELMODE, WM_CAPTURECHANGED,
    WM_CLOSE, WM_COMMAND, WM_COPYDATA, WM_CREATE, WM_CTLCOLORBTN, WM_CTLCOLORDLG, WM_CTLCOLOREDIT,
    WM_CTLCOLORSTATIC, WM_DESTROY, WM_DEVICECHANGE, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ERASEBKGND,
    WM_GETMINMAXINFO, WM_GETOBJECT, WM_HOTKEY, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_POWERBROADCAST, WM_QUIT, WM_SETCURSOR,
    WM_SETFOCUS, WM_SETFONT, WM_SETTINGCHANGE, WM_SIZE, WM_SYSCOLORCHANGE, WM_SYSCOMMAND,
    WM_SYSKEYDOWN, WM_THEMECHANGED, WM_TIMER, WM_WTSSESSION_CHANGE, WNDCLASSEXW, WS_BORDER,
    WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_EX_LAYERED, WS_EX_LAYOUTRTL, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_POPUP,
    WS_SYSMENU, WS_TABSTOP, WS_THICKFRAME, WS_VISIBLE,
};

use crate::a11y_tree::{
    bcp47_language_tag, build_intro_tree_update, build_overlay_tree_update,
    build_panel_tree_update, build_settings_tree_update, canonical_settings_focus_hit,
    settings_tab_selected_fixup, should_run_a11y_refresh, stepper_bounds_for_minus,
    stepper_plus_for_minus, A11yActionQueue, A11yDirtyFlags, A11yWindowKind,
    DeferredActivationHandler, OverlayA11yContext, PanelA11yContext, SettingsA11yContext,
    HOTKEY_CYCLE_PROFILES, INTRO_ROOT_ID, OVERLAY_ROOT_ID, PANEL_ROOT_ID, SETTINGS_ROOT_ID,
};

use crate::ipc::{
    find_worker_exe, start_ipc_reaper, IpcClient, IpcMessage, IpcReaper, WorkerStatus, WM_APP_IPC,
};
use crate::memory::{
    current_process_memory, memory_stats_pair_display_eq, process_memory_by_pid, MemoryStats,
};
use crate::renderer::{
    clamp_panel_focus, clamp_settings_focus, classify_monitors_tab_empty_state,
    compute_scroll_for_rect, draw_brightness_panel, draw_intro, draw_overlay_with_rtl,
    draw_settings_window, footer_tooltip_text, format_sensor_error, format_sensor_reading_line,
    hotkey_action_has_preset, hotkey_action_has_target, intro_dimensions,
    is_scrollable_settings_hit, overlay_dimensions, panel_width_for_text_scale,
    resolve_active_footer_tooltip, step_focus_index, BannerSeverity, BrushCache, HotkeyRegStatus,
    IntroHit, IntroLayout, IntroRenderState, PanelBanner, PanelHit, PanelLayout, PanelLayoutCache,
    PanelRenderState, PanelStrings, RenderResources, SettingsHit, SettingsLayout,
    SettingsLayoutCache, SettingsRenderState, SettingsTab, SliderKind, UpdateViewState,
    ACTIVE_MONITOR_TARGET, GITHUB_REPO_URL, MIN_SETTINGS_HEIGHT_DIP, MIN_SETTINGS_WIDTH_DIP,
    MIN_TARGET_SIZE_DIP, SETTINGS_HEIGHT_DIP, SETTINGS_WIDTH_DIP, TROUBLESHOOTING_GUIDE_URL,
};
use crate::theme::{
    apply_dwm_styling, build_high_contrast_palette, build_palette, is_high_contrast_active,
    is_windows_11, read_text_scale_factor, read_windows_accent_color, resolve_is_dark,
    taskbar_uses_dark_theme, Palette,
};
use crate::tray::{
    TrayIcon, TrayMenuLabels, MENU_QUIT, MENU_REFRESH, MENU_SETTINGS, MENU_SLEEP_MONITORS,
    MENU_TOGGLE_PANEL, WM_APP_TRAY,
};

const WM_APP_UPDATE: u32 = 0x8000 + 3; // WM_APP + 3
const WM_APP_PIPE: u32 = 0x8000 + 4; // WM_APP + 4
const WM_APP_UDP: u32 = 0x8000 + 5; // WM_APP + 5
const WM_APP_TASKBAR_WHEEL: u32 = 0x8000 + 6; // WM_APP + 6
const WM_APP_REPORT: u32 = 0x8000 + 7; // WM_APP + 7
const WM_APP_SETTINGS_SAVED: u32 = 0x8000 + 8; // WM_APP + 8
const WM_APP_LIGHT_SENSOR: u32 = 0x8000 + 9; // WM_APP + 9
const WM_APP_AUTOLAUNCH: u32 = 0x8000 + 10; // WM_APP + 10
const WM_APP_A11Y_ACTION: u32 = 0x8000 + 11; // WM_APP + 11
const WM_APP_A11Y_REFRESH: u32 = 0x8000 + 12; // WM_APP + 12
const WM_MOUSELEAVE: u32 = 0x02A3;

static TASKBAR_WHEEL_TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_RECT_CACHE: TaskbarRectCache = TaskbarRectCache::new();
static TASKBAR_SCROLL_MODE: AtomicU8 = AtomicU8::new(TaskbarScrollMode::TrayIconOnly.as_u8());
static TRAY_ICON_RECT_CACHE: TrayIconRectCache = TrayIconRectCache::new();

fn post_app_message(hwnd_raw: isize, msg: u32) {
    if hwnd_raw != 0 {
        unsafe {
            let _ = PostMessageW(HWND(hwnd_raw as *mut _), msg, WPARAM(0), LPARAM(0));
        }
    }
}

/// Dedicated OS thread hosting the global `WH_MOUSE_LL` hook and its own minimal message pump,
/// isolating system-wide mouse dispatch from any work on the main UI thread.
struct MouseHookThread {
    thread_id: u32,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl MouseHookThread {
    fn start(hinstance: HINSTANCE) -> Option<Self> {
        let hinst_raw = hinstance.0 as usize;
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Option<u32>>(1);
        let handle = std::thread::Builder::new()
            .name("tt-mouse-hook".to_string())
            .spawn(move || unsafe {
                let mut msg = MSG::default();
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                let tid = GetCurrentThreadId();
                let hinst = HINSTANCE(hinst_raw as *mut _);
                let Ok(hook) =
                    SetWindowsHookExW(WH_MOUSE_LL, Some(taskbar_wheel_hook_proc), hinst, 0)
                else {
                    let _ = ready_tx.send(None);
                    return;
                };
                let _ = ready_tx.send(Some(tid));
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let _ = UnhookWindowsHookEx(hook);
            })
            .ok()?;

        match ready_rx.recv() {
            Ok(Some(thread_id)) => Some(Self {
                thread_id,
                handle: Some(handle),
            }),
            _ => {
                let _ = handle.join();
                None
            }
        }
    }

    fn stop(mut self) {
        TASKBAR_WHEEL_TARGET_HWND.store(0, Ordering::Relaxed);
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

unsafe extern "system" fn taskbar_wheel_hook_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if code >= 0 && wparam.0 as u32 == WM_MOUSEWHEEL {
            let mode = TaskbarScrollMode::from_u8(TASKBAR_SCROLL_MODE.load(Ordering::Relaxed));
            if mode != TaskbarScrollMode::Off {
                let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
                let matched = match mode {
                    TaskbarScrollMode::Off => false,
                    TaskbarScrollMode::TrayIconOnly => {
                        TRAY_ICON_RECT_CACHE.contains_point(info.pt.x, info.pt.y)
                    }
                    TaskbarScrollMode::FullTaskbar => {
                        TASKBAR_RECT_CACHE.contains_point(info.pt.x, info.pt.y)
                    }
                };
                if matched {
                    let hwnd_val = TASKBAR_WHEEL_TARGET_HWND.load(Ordering::Relaxed);
                    if hwnd_val != 0 {
                        let delta = ((info.mouseData >> 16) as i16) as isize;
                        let _ = PostMessageW(
                            HWND(hwnd_val as *mut _),
                            WM_APP_TASKBAR_WHEEL,
                            WPARAM(delta as usize),
                            LPARAM(0),
                        );
                    }
                }
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}
const WM_LBUTTONUP_MSG: u32 = 0x0202;
const WM_RBUTTONUP_MSG: u32 = 0x0205;
const WM_MBUTTONUP_MSG: u32 = 0x0208;

const APP_VERSION: &str = env!("TWINKLE_TRAY_VERSION");

const TIMER_OVERLAY_HIDE: usize = 1;
const TIMER_MEMORY_REFRESH: usize = 2;
const TIMER_AUTOMATION: usize = 3;
const TIMER_TRANSITION: usize = 4;
const TIMER_WAKE_RETRY: usize = 5;
const TIMER_TRAY_FLUSH: usize = 6;
const TIMER_LIGHT_SENSOR: usize = 7;
const TIMER_SLEEP_DISPLAYS: usize = 8;
const TIMER_IDLE: usize = 9;
const TIMER_SETTING_CHANGE: usize = 10;
const SETTING_CHANGE_COALESCE_MS: u32 = 50;
const IDLE_POLL_INTERVAL_MS: u32 = 1000;
const COMMON_INPUT_CODES: &[u16] = &[0x0F, 0x10, 0x11, 0x12, 0x13, 0x14, 0x1B, 0x01, 0x03];
const SLEEP_DISPLAYS_DELAY_MS: u32 = 400;
const MIN_LIGHT_SENSOR_POLLING_MS: u64 = 500;
const SENSOR_SMOOTHING_WINDOW: usize = 4;
const SENSOR_HYSTERESIS_PERCENT: u8 = 2;
const MANUAL_OVERRIDE_GRACE_WINDOW: Duration = Duration::from_secs(15 * 60);
const MANUAL_OVERRIDE_LUX_DELTA_MIN: f64 = 25.0;
const MANUAL_OVERRIDE_LUX_RATIO: f64 = 0.25;
const TRAY_UPDATE_MIN_INTERVAL: Duration = Duration::from_millis(200);
const WAKE_CATCHUP_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct SettingRefreshMask {
    shell_geometry: bool,
    theme: bool,
    text_scale: bool,
    locale: bool,
}

impl SettingRefreshMask {
    const NONE: Self = Self {
        shell_geometry: false,
        theme: false,
        text_scale: false,
        locale: false,
    };

    const ALL: Self = Self {
        shell_geometry: true,
        theme: true,
        text_scale: true,
        locale: true,
    };

    const fn is_empty(self) -> bool {
        !self.shell_geometry && !self.theme && !self.text_scale && !self.locale
    }

    fn merge(&mut self, other: Self) {
        self.shell_geometry |= other.shell_geometry;
        self.theme |= other.theme;
        self.text_scale |= other.text_scale;
        self.locale |= other.locale;
    }

    fn take(&mut self) -> Self {
        std::mem::take(self)
    }
}

/// Pure classifier mapping Windows system broadcast messages (`WM_SETTINGCHANGE`,
/// `WM_SYSCOLORCHANGE`, `WM_THEMECHANGED`) to the minimal subset of subsystems that need refresh.
fn classify_setting_broadcast(msg: u32, wparam: usize, area: Option<&str>) -> SettingRefreshMask {
    match msg {
        WM_SYSCOLORCHANGE | WM_THEMECHANGED => SettingRefreshMask {
            theme: true,
            ..SettingRefreshMask::NONE
        },
        WM_SETTINGCHANGE => {
            let mut mask = SettingRefreshMask::NONE;
            let mut spi_matched = false;
            if wparam == SPI_SETWORKAREA.0 as usize {
                mask.shell_geometry = true;
                spi_matched = true;
            } else if wparam == SPI_SETHIGHCONTRAST.0 as usize {
                mask.theme = true;
                spi_matched = true;
            }

            match area {
                Some(s)
                    if s.eq_ignore_ascii_case("Environment")
                        || s.eq_ignore_ascii_case("Policy") => {}
                Some(s)
                    if s.eq_ignore_ascii_case("ImmersiveColorSet")
                        || s.eq_ignore_ascii_case("WindowsThemeElement") =>
                {
                    mask.theme = true;
                }
                Some(s) if s.eq_ignore_ascii_case("intl") => {
                    mask.locale = true;
                }
                Some(s) if s.eq_ignore_ascii_case("Accessibility") => {
                    mask.text_scale = true;
                    mask.theme = true;
                }
                Some(s)
                    if s.eq_ignore_ascii_case("TraySettings")
                        || s.eq_ignore_ascii_case("Taskbar") =>
                {
                    mask.shell_geometry = true;
                }
                Some(s) if !s.is_empty() => {
                    return SettingRefreshMask::ALL;
                }
                _ => {
                    if !spi_matched && wparam == 0 {
                        return SettingRefreshMask::ALL;
                    }
                }
            }
            mask
        }
        _ => SettingRefreshMask::NONE,
    }
}

/// Safely decodes `lparam` as a null-terminated UTF-16 `PCWSTR` **only** for `WM_SETTINGCHANGE`
/// with a non-null `lparam`. Never dereferences `lparam` for `WM_SYSCOLORCHANGE` or `WM_THEMECHANGED`.
unsafe fn decode_setting_change_area(msg: u32, lparam: LPARAM) -> Option<String> {
    if msg != WM_SETTINGCHANGE || lparam.0 == 0 {
        return None;
    }
    unsafe { PCWSTR(lparam.0 as *const u16).to_string().ok() }
}

/// Shared WCAG 2.2 SC 2.5.2 pointer-cancellation press tracker for non-slider buttons.
///
/// Arms a target on `WM_LBUTTONDOWN`, tracks whether the pointer stays over that target during
/// `WM_MOUSEMOVE`, and activates on `WM_LBUTTONUP` only if the release target matches the armed
/// target. Dragging off cancels activation; dragging back re-arms visual pressed feedback.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PointerPressState<H> {
    armed: Option<H>,
    over_target: bool,
}

impl<H> Default for PointerPressState<H> {
    fn default() -> Self {
        Self {
            armed: None,
            over_target: false,
        }
    }
}

impl<H: PartialEq> PointerPressState<H> {
    fn arm(&mut self, hit: H) {
        self.armed = Some(hit);
        self.over_target = true;
    }

    const fn is_armed(&self) -> bool {
        self.armed.is_some()
    }

    /// Updates whether the pointer is currently over the armed target.
    /// Returns `true` if the visual pressed state changed.
    fn update_hover(&mut self, hit: &H) -> bool {
        let next_over = self.armed.as_ref() == Some(hit);
        let changed = next_over != self.over_target;
        self.over_target = next_over;
        changed
    }

    /// Completes a pointer press on `WM_LBUTTONUP`.
    /// Always clears armed state, and returns `Some(target)` iff the release hit matches the armed target.
    fn release(&mut self, hit: &H) -> Option<H> {
        self.over_target = false;
        let armed = self.armed.take()?;
        if &armed == hit {
            Some(armed)
        } else {
            None
        }
    }

    /// Cancels any active press (e.g. on `WM_CAPTURECHANGED`, `WM_CANCELMODE`, inactivation, or hide).
    /// Returns `true` if a press was armed.
    fn cancel(&mut self) -> bool {
        let was_armed = self.armed.take().is_some();
        self.over_target = false;
        was_armed
    }

    /// Returns the currently pressed hit for visual active-state rendering, or `None` if no press
    /// is armed or the pointer has dragged off the armed target.
    fn active_hit(&self) -> Option<&H> {
        if self.over_target {
            self.armed.as_ref()
        } else {
            None
        }
    }
}

/// Pure guard for `apply_sdr_change`: skips non-HDR monitors and unchanged rounded SDR percentages
/// during drag (`force_send == false`), while preserving `force_send == true`, `current_nits == None`,
/// and DDC-disabled HDR monitors (which still support SDR white level via DisplayConfig).
fn should_apply_sdr_change(
    is_hdr: bool,
    current_nits: Option<f32>,
    clamped: u8,
    force_send: bool,
) -> bool {
    if !is_hdr {
        return false;
    }
    if force_send {
        return true;
    }
    current_nits.map(tt_core::sdr_nits_to_percent) != Some(clamped)
}

/// Pure policy helper: slider `WM_KEYDOWN` stepping already requests a coalesced panel repaint and
/// UIA sync via `apply_slider_change`, so it must not return a duplicate `DeferredAction::RenderPanel`.
fn panel_slider_keydown_actions(_handled_slider: bool) -> Vec<DeferredAction> {
    Vec::new()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrayRateAction {
    SendNow,
    ScheduleTimer(u32),
    Defer,
}

#[derive(Debug, Default)]
struct TrayRateLimiter {
    last_sent: Option<Instant>,
    timer_armed: bool,
}

impl TrayRateLimiter {
    fn new() -> Self {
        Self::default()
    }

    fn request(&mut self, now: Instant, immediate: bool) -> TrayRateAction {
        if immediate {
            self.last_sent = Some(now);
            self.timer_armed = false;
            return TrayRateAction::SendNow;
        }
        match self.last_sent {
            None => {
                self.last_sent = Some(now);
                self.timer_armed = false;
                TrayRateAction::SendNow
            }
            Some(prev) => {
                let elapsed = now.saturating_duration_since(prev);
                if elapsed >= TRAY_UPDATE_MIN_INTERVAL {
                    self.last_sent = Some(now);
                    self.timer_armed = false;
                    TrayRateAction::SendNow
                } else if self.timer_armed {
                    TrayRateAction::Defer
                } else {
                    self.timer_armed = true;
                    let remaining = TRAY_UPDATE_MIN_INTERVAL
                        .saturating_sub(elapsed)
                        .as_millis()
                        .clamp(1, u32::MAX as u128) as u32;
                    TrayRateAction::ScheduleTimer(remaining)
                }
            }
        }
    }

    fn on_timer_fired(&mut self, now: Instant) -> bool {
        if !self.timer_armed {
            return false;
        }
        self.timer_armed = false;
        self.last_sent = Some(now);
        true
    }
}

fn compute_overlay_position(work: RECT, w: i32, h: i32, gap: i32) -> (i32, i32) {
    let max_x = (work.right - w).max(work.left);
    let x = (work.left + ((work.right - work.left) - w) / 2).clamp(work.left, max_x);
    let y = (work.bottom - h - gap).max(work.top + gap);
    (x, y)
}

const HOTKEY_UP_ID: i32 = 1;
const HOTKEY_DOWN_ID: i32 = 2;
const HOTKEY_BASE_ID: i32 = 10;

const PANEL_CLASS: PCWSTR = w!("TwinkleTrayRs.Panel");
const OVERLAY_CLASS: PCWSTR = w!("TwinkleTrayRs.Overlay");
const SETTINGS_CLASS: PCWSTR = w!("TwinkleTrayRs.Settings");
const INTRO_CLASS: PCWSTR = w!("TwinkleTrayRs.Intro");

pub struct LaunchOptions {
    pub show_on_start: bool,
    pub open_settings: bool,
    pub open_intro: bool,
    pub mock_mode: bool,
    pub udp_mode: bool,
    pub theme_override: Option<ThemeMode>,
    pub initial_cli: Option<CliArgs>,
}

/// Returns `true` when the standalone First-Run Intro window should open on startup.
fn should_show_intro_on_startup(settings: &AppSettings, opts: &LaunchOptions) -> bool {
    if opts.open_intro {
        return true;
    }
    !settings.intro_shown
        && opts.initial_cli.is_none()
        && !opts.show_on_start
        && !opts.open_settings
}

/// Deferred Win32 window operations executed **after** dropping any `RefMut<AppState>` borrow,
/// eliminating synchronous WndProc re-entrancy (`BorrowMutError` / `0xC0000409`).
#[derive(Debug, Clone)]
enum DeferredAction {
    ShowPanel { activate: bool },
    ResizePanelIfVisible,
    ResizeIntroIfVisible,
    ResizeOverlayIfVisible,
    HidePanel,
    ShowOverlay,
    HideOverlay,
    ShowSettings,
    HideSettings,
    ShowIntro,
    HideIntro,
    RefreshDwmOnVisible,
    RenderPanel,
    RenderSettings,
    RenderIntro,
    RenderOverlay,
    ShowTrayMenu { panel_visible: bool },
    SyncAutomationTimer,
    SyncTransitionTimer,
    SyncWakeRetryTimer(Option<u32>),
    SyncMemoryTimer,
    SuspendHotkeys,
    ReregisterHotkeys,
    PromptMonitorRename { index: usize },
    PromptSolarCoords,
    PromptTimeRuleTime { index: usize },
    PromptHotkeyVcp { index: usize },
}

#[derive(Default)]
struct RenderTargetSlot {
    rt: Option<ID2D1HwndRenderTarget>,
    brushes: BrushCache,
}

impl RenderTargetSlot {
    fn clear(&mut self) {
        // Drop device-dependent brushes strictly before releasing the render target.
        self.brushes.clear();
        self.rt = None;
    }
}

const SENSOR_A11Y_LUX_COOLDOWN: Duration = Duration::from_secs(2);

#[derive(Debug, Default)]
struct SensorA11yThrottle {
    last_lux_text: Option<String>,
    last_error: Option<SensorError>,
    last_announced_at: Option<Instant>,
}

impl SensorA11yThrottle {
    fn should_announce(
        &mut self,
        lux: Option<f64>,
        error: Option<&SensorError>,
        now: Instant,
    ) -> bool {
        let next_err = error.cloned();
        let err_changed = self.last_error != next_err;
        let next_lux_text = lux.map(|v| format!("{v:.1}"));
        if err_changed {
            self.last_error = next_err;
            self.last_lux_text = next_lux_text;
            self.last_announced_at = Some(now);
            return true;
        }
        if next_err.is_some() {
            return false;
        }
        if self.last_lux_text == next_lux_text {
            return false;
        }
        let cooldown_elapsed = self
            .last_announced_at
            .is_none_or(|prev| now.saturating_duration_since(prev) >= SENSOR_A11Y_LUX_COOLDOWN);
        if cooldown_elapsed {
            self.last_lux_text = next_lux_text;
            self.last_announced_at = Some(now);
            true
        } else {
            false
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepperKeyAction {
    Increment,
    Decrement,
    Home,
    End,
}

fn classify_stepper_key(vk: u32, is_rtl: bool) -> Option<StepperKeyAction> {
    if vk == VK_UP.0 as u32 {
        Some(StepperKeyAction::Increment)
    } else if vk == VK_DOWN.0 as u32 {
        Some(StepperKeyAction::Decrement)
    } else if vk == VK_RIGHT.0 as u32 {
        Some(if is_rtl {
            StepperKeyAction::Decrement
        } else {
            StepperKeyAction::Increment
        })
    } else if vk == VK_LEFT.0 as u32 {
        Some(if is_rtl {
            StepperKeyAction::Increment
        } else {
            StepperKeyAction::Decrement
        })
    } else if vk == VK_HOME.0 as u32 {
        Some(StepperKeyAction::Home)
    } else if vk == VK_END.0 as u32 {
        Some(StepperKeyAction::End)
    } else {
        None
    }
}

fn active_language_option_index(settings: &AppSettings) -> usize {
    if settings.language.eq_ignore_ascii_case("system") {
        return 0;
    }
    tt_i18n::LANGUAGES
        .iter()
        .position(|lang| lang.code.eq_ignore_ascii_case(&settings.language))
        .map_or(0, |idx| idx + 1)
}

fn step_language_option(current: usize, total: usize, vk: u32) -> Option<usize> {
    if total == 0 {
        return None;
    }
    let last = total - 1;
    let clamped = current.min(last);
    if vk == VK_UP.0 as u32 {
        Some(clamped.saturating_sub(1))
    } else if vk == VK_DOWN.0 as u32 {
        Some((clamped + 1).min(last))
    } else if vk == VK_HOME.0 as u32 {
        Some(0)
    } else if vk == VK_END.0 as u32 {
        Some(last)
    } else {
        None
    }
}

fn should_arm_memory_timer(settings_visible: bool, tab: SettingsTab) -> bool {
    settings_visible && tab == SettingsTab::About
}

fn render_target_type_candidates(hardware_rendering: bool) -> &'static [D2D1_RENDER_TARGET_TYPE] {
    if hardware_rendering {
        &[
            D2D1_RENDER_TARGET_TYPE_DEFAULT,
            D2D1_RENDER_TARGET_TYPE_SOFTWARE,
        ]
    } else {
        &[D2D1_RENDER_TARGET_TYPE_SOFTWARE]
    }
}

#[derive(Debug, Clone)]
struct RegisteredHotkey {
    id: i32,
    binding_id: String,
    action: String,
    target_monitor: Option<String>,
    brightness_value: u8,
    cycle_presets: Vec<u8>,
    vcp_code: Option<u8>,
    vcp_value: Option<u16>,
    input_code: Option<u16>,
}

fn should_suppress_overlay(disable_overlay: bool, fullscreen_active: bool) -> bool {
    disable_overlay || fullscreen_active
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SolarCoordField {
    Latitude,
    Longitude,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VcpField {
    Code,
    Value,
}

fn parse_solar_coordinates(
    lat_str: &str,
    lon_str: &str,
) -> Result<(f64, f64), (SolarCoordField, &'static str)> {
    let lat = lat_str.trim().parse::<f64>().map_err(|_| {
        (
            SolarCoordField::Latitude,
            "Enter valid decimal numbers for latitude and longitude.",
        )
    })?;
    let lon = lon_str.trim().parse::<f64>().map_err(|_| {
        (
            SolarCoordField::Longitude,
            "Enter valid decimal numbers for latitude and longitude.",
        )
    })?;
    if !lat.is_finite() || !(-90.0..=90.0).contains(&lat) {
        return Err((
            SolarCoordField::Latitude,
            "Latitude must be between -90.0 and 90.0.",
        ));
    }
    if !lon.is_finite() || !(-180.0..=180.0).contains(&lon) {
        return Err((
            SolarCoordField::Longitude,
            "Longitude must be between -180.0 and 180.0.",
        ));
    }
    Ok((lat, lon))
}

fn parse_exact_24h_time(input: &str) -> Result<String, &'static str> {
    let trimmed = input.trim();
    let Some((h_str, m_str)) = trimmed.split_once(':') else {
        return Err("Use 24-hour HH:MM format (e.g. 07:30 or 21:15).");
    };
    if h_str.is_empty()
        || h_str.len() > 2
        || m_str.is_empty()
        || m_str.len() > 2
        || !h_str.bytes().all(|b| b.is_ascii_digit())
        || !m_str.bytes().all(|b| b.is_ascii_digit())
    {
        return Err("Use 24-hour HH:MM format (e.g. 07:30 or 21:15).");
    }
    let hour = h_str
        .parse::<u8>()
        .map_err(|_| "Hour must be between 00 and 23.")?;
    let min = m_str
        .parse::<u8>()
        .map_err(|_| "Minute must be between 00 and 59.")?;
    if hour > 23 || min > 59 {
        return Err("Time must be between 00:00 and 23:59.");
    }
    Ok(format!("{hour:02}:{min:02}"))
}

fn parse_vcp_code_value(
    code_str: &str,
    val_str: &str,
    allow_arbitrary_vcp: bool,
) -> Result<(u8, u16), (VcpField, &'static str)> {
    let c_trimmed = code_str.trim();
    let code = if let Some(hex) = c_trimmed
        .strip_prefix("0x")
        .or_else(|| c_trimmed.strip_prefix("0X"))
    {
        u8::from_str_radix(hex, 16)
            .map_err(|_| (VcpField::Code, "VCP code must be hex (e.g. 0x12)."))?
    } else {
        c_trimmed
            .parse::<u8>()
            .or_else(|_| u8::from_str_radix(c_trimmed, 16))
            .map_err(|_| (VcpField::Code, "VCP code must be hex (e.g. 0x12) or 0–255."))?
    };
    if !is_vcp_code_allowed(code, allow_arbitrary_vcp) {
        return Err((
            VcpField::Code,
            "That VCP code is blocked for display safety.",
        ));
    }
    let v_trimmed = val_str.trim();
    let val = if let Some(hex) = v_trimmed
        .strip_prefix("0x")
        .or_else(|| v_trimmed.strip_prefix("0X"))
    {
        u16::from_str_radix(hex, 16)
            .map_err(|_| (VcpField::Value, "Value must be a number (0–65535)."))?
    } else {
        v_trimmed
            .parse::<u16>()
            .map_err(|_| (VcpField::Value, "Value must be a number (0–65535)."))?
    };
    Ok((code, val))
}

fn step_input_code(current: u16, delta: isize) -> u16 {
    let cur_idx = COMMON_INPUT_CODES
        .iter()
        .position(|&c| c == current)
        .unwrap_or(2) as isize;
    let next_idx = (cur_idx + delta).rem_euclid(COMMON_INPUT_CODES.len() as isize) as usize;
    COMMON_INPUT_CODES[next_idx]
}

fn match_monitor_by_gdi_name(monitors: &[MonitorInfo], gdi_name: &str) -> Option<usize> {
    let needle = gdi_name.trim();
    if needle.is_empty() {
        return None;
    }
    monitors.iter().position(|m| {
        m.gdi_device_name
            .as_deref()
            .is_some_and(|n| n.eq_ignore_ascii_case(needle))
    })
}

fn hmonitor_gdi_device_name(hmon: windows::Win32::Graphics::Gdi::HMONITOR) -> Option<String> {
    if hmon.is_invalid() {
        return None;
    }
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    let ok = unsafe {
        GetMonitorInfoW(
            hmon,
            (&mut info.monitorInfo as *mut MONITORINFO).cast::<MONITORINFO>(),
        )
        .as_bool()
    };
    if !ok {
        return None;
    }
    let len = info
        .szDevice
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(info.szDevice.len());
    let name = String::from_utf16_lossy(&info.szDevice[..len]);
    (!name.is_empty()).then_some(name)
}

fn resolve_active_monitor_index(monitors: &[MonitorInfo]) -> Option<usize> {
    unsafe {
        let mut cursor = POINT::default();
        if GetCursorPos(&mut cursor).is_ok() {
            let hmon = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
            if let Some(name) = hmonitor_gdi_device_name(hmon)
                && let Some(idx) = match_monitor_by_gdi_name(monitors, &name)
            {
                return Some(idx);
            }
        }
        let fg = GetForegroundWindow();
        if !fg.0.is_null() {
            let hmon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
            if let Some(name) = hmonitor_gdi_device_name(hmon)
                && let Some(idx) = match_monitor_by_gdi_name(monitors, &name)
            {
                return Some(idx);
            }
        }
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        if let Some(name) = hmonitor_gdi_device_name(hmon)
            && let Some(idx) = match_monitor_by_gdi_name(monitors, &name)
        {
            return Some(idx);
        }
    }
    monitors.iter().position(|m| !m.disabled)
}

#[derive(Debug, Clone)]
enum HotkeyCaptureState {
    Existing {
        index: usize,
        previous_accelerator: String,
    },
    NewDraft(HotkeyBinding),
}

#[derive(Debug, Clone, Copy)]
struct ManualSensorOverride {
    lux_at_override: Option<f64>,
    overridden_at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AutolaunchReconcileAction {
    UpToDate,
    SyncDisabled,
    RefreshPath,
}

fn effective_light_sensor_polling_ms(polling_ms: u64) -> u32 {
    polling_ms
        .max(MIN_LIGHT_SENSOR_POLLING_MS)
        .min(u32::MAX as u64) as u32
}

fn effective_light_sensor_backoff_ms(base_ms: u32, error_level: u32) -> u32 {
    let shift = error_level.min(16);
    let factor = 1u32 << shift;
    base_ms.saturating_mul(factor).min(60_000)
}

fn should_apply_sensor_target(
    monitor_id: &str,
    target: u8,
    current_lux: Option<f64>,
    now: Instant,
    last_applied: &HashMap<String, u8>,
    overrides: &mut HashMap<String, ManualSensorOverride>,
) -> bool {
    if let Some(ov) = overrides.get(monitor_id).copied() {
        let grace_expired =
            now.saturating_duration_since(ov.overridden_at) >= MANUAL_OVERRIDE_GRACE_WINDOW;
        let lux_shifted = match (current_lux, ov.lux_at_override) {
            (Some(cur), Some(base)) => {
                let threshold =
                    (base.abs() * MANUAL_OVERRIDE_LUX_RATIO).max(MANUAL_OVERRIDE_LUX_DELTA_MIN);
                (cur - base).abs() >= threshold
            }
            _ => false,
        };
        if !grace_expired && !lux_shifted {
            return false;
        }
        overrides.remove(monitor_id);
    }

    if let Some(&prev) = last_applied.get(monitor_id)
        && prev.abs_diff(target) < SENSOR_HYSTERESIS_PERCENT
    {
        return false;
    }
    true
}

fn decide_autolaunch_reconcile(
    existing_cmd: Option<&str>,
    expected_cmd: &str,
) -> AutolaunchReconcileAction {
    match existing_cmd {
        None => AutolaunchReconcileAction::SyncDisabled,
        Some(existing) if existing.trim().eq_ignore_ascii_case(expected_cmd.trim()) => {
            AutolaunchReconcileAction::UpToDate
        }
        Some(_) => AutolaunchReconcileAction::RefreshPath,
    }
}

fn default_hotkeys_to_register(bindings: &[HotkeyBinding]) -> (bool, bool) {
    let mod_mask = HK_MOD_CONTROL | HK_MOD_ALT | HK_MOD_SHIFT | HK_MOD_WIN;
    let default_up = (HK_MOD_CONTROL | HK_MOD_ALT, VK_UP.0 as u32);
    let default_down = (HK_MOD_CONTROL | HK_MOD_ALT, VK_DOWN.0 as u32);
    let mut up_claimed = false;
    let mut down_claimed = false;

    for b in bindings {
        if !b.enabled || b.accelerator.trim().is_empty() {
            continue;
        }
        if let Ok(combo) = parse_accelerator(&b.accelerator) {
            let norm_key = (combo.modifiers & mod_mask, combo.vk);
            if norm_key == default_up {
                up_claimed = true;
            }
            if norm_key == default_down {
                down_claimed = true;
            }
        }
    }
    (!up_claimed, !down_claimed)
}

struct AppState {
    res: Option<RenderResources>,
    settings: AppSettings,
    catalog: Catalog,
    panel_strings: PanelStrings,
    tray_labels: TrayMenuLabels,
    rename_dialog_strings: RenameDialogStrings,
    is_rtl: bool,
    text_scale: f32,
    is_win11: bool,
    accent_rgb: (u8, u8, u8),
    palette: Palette,

    panel_hwnd: HWND,
    overlay_hwnd: HWND,
    settings_hwnd: HWND,
    intro_hwnd: HWND,

    panel_rt: RenderTargetSlot,
    overlay_rt: RenderTargetSlot,
    settings_rt: RenderTargetSlot,
    intro_rt: RenderTargetSlot,
    panel_layout_cache: PanelLayoutCache,
    settings_layout_cache: SettingsLayoutCache,
    panel_scroll_y: f32,
    panel_max_height_dip: Option<f32>,
    language_dropdown_open: bool,

    tray: Option<TrayIcon>,
    tray_limiter: TrayRateLimiter,
    taskbar_created_msg: u32,
    ipc: Option<IpcClient>,
    ipc_reaper: Option<IpcReaper>,
    settings_writer: Option<SettingsWriter>,
    settings_save_rx: Option<Receiver<Result<(), String>>>,
    light_sensor_worker: Option<LightSensorWorker>,
    light_sensor_error_backoff_level: u32,
    autolaunch_tx: Option<Sender<Result<bool, String>>>,
    autolaunch_rx: Option<Receiver<Result<bool, String>>>,
    worker_status: WorkerStatus,
    monitors: Vec<MonitorInfo>,
    expanded_features: HashSet<String>,
    expanded_time_rules: HashSet<usize>,
    idle_controller: IdleDimmingController,
    media_monitor: Option<MediaPlaybackMonitor>,

    panel_hover: PanelHit,
    panel_pressed: PointerPressState<PanelHit>,
    panel_focus: PanelHit,
    panel_tooltip_dismissed_for: Option<PanelHit>,
    panel_active_slider: Option<(String, SliderKind)>,
    panel_tracking_mouse: bool,
    last_ipc_send: Instant,
    last_brightness_target: HashMap<(String, BrightnessChannel), (Instant, u8)>,
    last_feature_target: HashMap<(String, u8), (Instant, u8)>,
    confirmed_monitor_values: HashMap<String, ConfirmedMonitorValues>,
    known_displays: BTreeMap<String, u8>,
    known_displays_writer: Option<KnownDisplaysWriter>,
    pending_auto_apply: Option<AutoApplyWindow>,

    settings_tab: SettingsTab,
    settings_scroll_y: f32,
    settings_sidebar_scroll_y: f32,
    settings_hover: SettingsHit,
    settings_pressed: PointerPressState<SettingsHit>,
    settings_focus: SettingsHit,
    settings_tracking_mouse: bool,
    monitor_drag_source: Option<usize>,
    monitor_drag_target: Option<usize>,
    intro_hover: IntroHit,
    intro_pressed: PointerPressState<IntroHit>,
    intro_focus: IntroHit,
    intro_tracking_mouse: bool,
    keyboard_focus_visible: bool,
    pending_setting_refresh: SettingRefreshMask,
    a11y_panel: Option<A11yAdapter>,
    a11y_settings: Option<A11yAdapter>,
    a11y_overlay: Option<A11yAdapter>,
    a11y_intro: Option<A11yAdapter>,
    a11y_panel_map: HashMap<NodeId, PanelHit>,
    a11y_settings_map: HashMap<NodeId, SettingsHit>,
    a11y_intro_map: HashMap<NodeId, IntroHit>,
    a11y_action_queue: Option<A11yActionQueue>,
    a11y_dirty: A11yDirtyFlags,
    self_mem: MemoryStats,
    worker_mem: Option<MemoryStats>,
    current_lux: Option<f64>,
    current_sensor_error: Option<SensorError>,
    sensor_a11y_throttle: SensorA11yThrottle,
    lux_smoother: LuxSmoother,
    last_sensor_target: HashMap<String, u8>,
    manual_sensor_overrides: HashMap<String, ManualSensorOverride>,
    last_toggle_time: Instant,
    scheduler: TimeScheduler,
    startup_schedule_checked: bool,
    pending_wake_catchup: Option<Instant>,
    active_transitions: HashMap<String, (u8, AdjustmentSpeed)>,
    transition_timer_interval_ms: Option<u64>,

    registered_hotkeys: Vec<RegisteredHotkey>,
    hotkey_statuses: Vec<HotkeyRegStatus>,
    hotkey_capture: Option<HotkeyCaptureState>,
    hotkey_cycle_state: HotkeyCycleState,
    pending_cli: Option<CliArgs>,

    storage_paths: StoragePaths,
    storage_label: String,
    update_status: UpdateStatus,
    update_rx: Option<Receiver<UpdateStatus>>,
    pipe_server: Option<NamedPipeServer>,
    pipe_rx: Option<Receiver<PipeRequest>>,
    udp_server: Option<UdpCommandServer>,
    udp_rx: Option<Receiver<PipeRequest>>,
    _power_guard: Option<PowerNotificationGuard>,
    _session_guard: Option<SessionNotificationGuard>,
    _device_guard: Option<DeviceNotificationGuard>,
    lifecycle: LifecycleState,
    lid_closed: bool,
    panel_banner: Option<PanelBanner>,
    report_status: Option<String>,
    report_rx: Option<Receiver<Result<std::path::PathBuf, String>>>,
    settings_load_warning: Option<String>,
    settings_save_warning: Option<String>,
    autolaunch_warning: Option<String>,
    settings_save_blocked: bool,
    reset_confirm_pending: bool,
}

const AUTO_APPLY_WINDOW_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone)]
struct AutoApplyWindow {
    armed_at: Instant,
    applied_keys: HashSet<String>,
}

impl AutoApplyWindow {
    fn new() -> Self {
        Self {
            armed_at: Instant::now(),
            applied_keys: HashSet::new(),
        }
    }

    fn is_expired(&self) -> bool {
        self.armed_at.elapsed() > AUTO_APPLY_WINDOW_TIMEOUT
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BrightnessRoute {
    Sdr(u8),
    Gamma(u8),
    Hardware { hw: u8, gamma: Option<u8> },
    Blocked,
}

fn matches_monitor_list(list: &[String], m: &MonitorInfo) -> bool {
    list.iter().any(|k| k == &m.key || k == &m.id)
}

fn compute_monitor_hw_target(
    settings: &AppSettings,
    m: &MonitorInfo,
    ui_percent: u8,
) -> (u8, Option<u8>) {
    ui_to_hardware_targets(settings, m, ui_percent)
}

fn resolve_brightness_route(
    m: &MonitorInfo,
    settings: &AppSettings,
    ui_percent: u8,
) -> BrightnessRoute {
    let clamped = ui_percent.min(100);
    if m.is_hdr && matches_monitor_list(&settings.sdr_as_main_slider, m) {
        return BrightnessRoute::Sdr(clamped);
    }
    if !m.is_hdr && matches_monitor_list(&settings.gamma_as_main_slider, m) {
        return BrightnessRoute::Gamma(clamped);
    }
    if m.disabled || matches_monitor_list(&settings.disabled_ddc_displays, m) {
        return BrightnessRoute::Blocked;
    }
    let (hw, gamma) = compute_monitor_hw_target(settings, m, clamped);
    BrightnessRoute::Hardware { hw, gamma }
}

fn filter_visible_monitor_indices(
    monitors: &[MonitorInfo],
    settings: &AppSettings,
    lid_closed: bool,
) -> Vec<usize> {
    monitors
        .iter()
        .enumerate()
        .filter(|(_, m)| {
            if matches_monitor_list(&settings.hidden_displays, m) {
                return false;
            }
            if settings.hide_closed_lid && lid_closed && m.is_internal {
                return false;
            }
            true
        })
        .map(|(i, _)| i)
        .collect()
}

#[derive(Debug, Clone, Default)]
struct ConfirmedMonitorValues {
    brightness: u8,
    brightness_raw: u32,
    contrast: u8,
    volume: u8,
    volume_max: u32,
    muted: bool,
    power_on: bool,
    current_input: Option<u16>,
    sdr_white_level_nits: Option<f32>,
    gamma_brightness: Option<u8>,
}

impl ConfirmedMonitorValues {
    fn from_monitor(m: &MonitorInfo) -> Self {
        Self {
            brightness: m.brightness,
            brightness_raw: m.brightness_raw,
            contrast: m.contrast,
            volume: m.volume,
            volume_max: m.volume_max,
            muted: m.muted,
            power_on: m.power_on,
            current_input: m.current_input,
            sdr_white_level_nits: m.sdr_white_level_nits,
            gamma_brightness: m.gamma_brightness,
        }
    }

    fn apply_to(&self, m: &mut MonitorInfo) {
        m.brightness = self.brightness;
        m.brightness_raw = self.brightness_raw;
        m.contrast = self.contrast;
        m.volume = self.volume;
        m.volume_max = self.volume_max;
        m.muted = self.muted;
        m.power_on = self.power_on;
        m.current_input = self.current_input;
        m.sdr_white_level_nits = self.sdr_white_level_nits;
        m.gamma_brightness = self.gamma_brightness;
    }
}

fn is_quarantine_error(code: &str, message: &str) -> bool {
    code == "ddc_quarantined" || message.to_ascii_lowercase().contains("quarantin")
}

fn is_quarantine_warning(message: &str) -> bool {
    message.to_ascii_lowercase().contains("quarantin")
}

fn rollback_monitor_state(
    monitor_id: &str,
    monitors: &mut [MonitorInfo],
    confirmed_monitor_values: &HashMap<String, ConfirmedMonitorValues>,
    last_brightness_target: &mut HashMap<(String, BrightnessChannel), (Instant, u8)>,
    last_feature_target: &mut HashMap<(String, u8), (Instant, u8)>,
) -> bool {
    let prev_brightness_len = last_brightness_target.len();
    last_brightness_target.retain(|(id, _), _| id != monitor_id);
    let cleared_brightness = last_brightness_target.len() != prev_brightness_len;
    let prev_feature_len = last_feature_target.len();
    last_feature_target.retain(|(id, _), _| id != monitor_id);
    let cleared_feature = last_feature_target.len() != prev_feature_len;

    let mut reverted = false;
    if let Some(confirmed) = confirmed_monitor_values.get(monitor_id)
        && let Some(m) = monitors.iter_mut().find(|m| m.id == monitor_id)
    {
        confirmed.apply_to(m);
        reverted = true;
    }
    cleared_brightness || cleared_feature || reverted
}

/// Preserves prior software gamma / main-slider state across a fresh `IpcMessage::Monitors`
/// enumeration, recomputes UI brightness via the unified inverse codec, and returns
/// `(monitor_id, gamma_percent)` pairs for non-HDR displays that need active gamma dimming
/// (`< 100`) restored via `SetGammaBrightness`.
fn merge_refreshed_monitors(
    prior: &[MonitorInfo],
    list: &mut [MonitorInfo],
    settings: &AppSettings,
) -> Vec<(String, u8)> {
    let mut gamma_restores = Vec::new();
    for m in list.iter_mut() {
        let prev = prior
            .iter()
            .find(|p| p.id == m.id || (!m.key.is_empty() && p.key == m.key));
        if let Some(p) = prev {
            if !m.is_hdr && m.gamma_brightness.is_none() {
                m.gamma_brightness = p.gamma_brightness;
            }
            if uses_gamma_main_slider(m, settings) {
                if let Some(g) = m.gamma_brightness {
                    m.brightness = g;
                } else {
                    m.brightness = p.brightness;
                }
            }
        }
        if !uses_gamma_main_slider(m, settings) {
            m.brightness = hardware_to_ui_brightness(settings, m, m.brightness, m.gamma_brightness);
        }
        if !m.is_hdr
            && let Some(g) = m.gamma_brightness
            && g < 100
        {
            gamma_restores.push((m.id.clone(), g));
        }
    }
    gamma_restores
}

/// Applies a channel-typed `BrightnessUpdated` echo to `monitors` and `confirmed_monitor_values`,
/// suppressing stale echoes per `(monitor_id, channel)` and inverting hardware/extended-minimum/
/// calibration transforms only when the channel matches the active main slider mode.
/// Returns `true` if visible panel/tooltip state changed.
#[allow(clippy::too_many_arguments)]
fn apply_brightness_echo(
    id: &str,
    value: u8,
    raw: u32,
    channel: BrightnessChannel,
    is_dragging: bool,
    settings: &AppSettings,
    monitors: &mut [MonitorInfo],
    confirmed_monitor_values: &mut HashMap<String, ConfirmedMonitorValues>,
    last_brightness_target: &mut HashMap<(String, BrightnessChannel), (Instant, u8)>,
) -> bool {
    let target_key = (id.to_string(), channel);
    let suppress = match last_brightness_target.get(&target_key).copied() {
        Some((_, target)) if value == target => {
            last_brightness_target.remove(&target_key);
            false
        }
        Some((ts, _)) if ts.elapsed() < Duration::from_millis(1500) => true,
        Some(_) => {
            last_brightness_target.remove(&target_key);
            false
        }
        None => false,
    };

    let Some(m) = monitors.iter_mut().find(|m| m.id == id) else {
        return false;
    };
    let entry = confirmed_monitor_values
        .entry(id.to_string())
        .or_insert_with(|| ConfirmedMonitorValues::from_monitor(m));

    match channel {
        BrightnessChannel::Sdr => {
            let nits = percent_to_sdr_nits(value);
            entry.sdr_white_level_nits = Some(nits);
            let sdr_is_main = uses_sdr_slider(m, settings);
            if sdr_is_main {
                entry.brightness = value;
            }
            if !is_dragging && !suppress {
                m.sdr_white_level_nits = Some(nits);
                if sdr_is_main {
                    m.brightness = value;
                }
                true
            } else {
                false
            }
        }
        BrightnessChannel::Gamma => {
            entry.gamma_brightness = Some(value);
            let gamma_is_main = uses_gamma_main_slider(m, settings);
            let extend_active = resolve_extended_minimum_breakpoint(settings, m).is_some()
                && !uses_sdr_slider(m, settings)
                && !gamma_is_main;
            let recomputed_ui = if gamma_is_main {
                Some(value)
            } else if extend_active {
                let hw_pct =
                    raw_to_percent_range(m.brightness_raw, m.brightness_min, m.brightness_max);
                Some(hardware_to_ui_brightness(settings, m, hw_pct, Some(value)))
            } else {
                None
            };
            if let Some(ui_val) = recomputed_ui {
                entry.brightness = ui_val;
            }
            if !is_dragging && !suppress {
                m.gamma_brightness = Some(value);
                if let Some(ui_val) = recomputed_ui {
                    m.brightness = ui_val;
                }
                true
            } else {
                false
            }
        }
        BrightnessChannel::Hardware => {
            let hw_is_main = !uses_sdr_slider(m, settings) && !uses_gamma_main_slider(m, settings);
            let ui_val = hardware_to_ui_brightness(settings, m, value, m.gamma_brightness);
            entry.brightness_raw = raw;
            if hw_is_main {
                entry.brightness = ui_val;
            }
            if !is_dragging && !suppress {
                m.brightness_raw = raw;
                if hw_is_main {
                    m.brightness = ui_val;
                }
                true
            } else if !suppress {
                m.brightness_raw = raw;
                false
            } else {
                false
            }
        }
    }
}

/// Applies an external Windows OS brightness notification (`GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS`)
/// to internal panel monitors without sending any IPC writes back to `tt-monitor`.
/// Suppresses feedback loops when a recent outbound `Hardware` target matches `hw_percent`.
fn apply_external_os_brightness(
    hw_percent: u8,
    settings: &AppSettings,
    monitors: &mut [MonitorInfo],
    confirmed_monitor_values: &mut HashMap<String, ConfirmedMonitorValues>,
    last_brightness_target: &mut HashMap<(String, BrightnessChannel), (Instant, u8)>,
) -> bool {
    let clamped = hw_percent.min(100);
    let mut changed = false;
    for m in monitors.iter_mut() {
        if !(m.is_internal || m.monitor_type == tt_core::MonitorType::Wmi) {
            continue;
        }
        let target_key = (m.id.clone(), BrightnessChannel::Hardware);
        if let Some((ts, target)) = last_brightness_target.get(&target_key).copied()
            && ts.elapsed() < Duration::from_millis(1500)
            && target == clamped
        {
            continue;
        }
        let ui_val = hardware_to_ui_brightness(settings, m, clamped, m.gamma_brightness);
        let entry = confirmed_monitor_values
            .entry(m.id.clone())
            .or_insert_with(|| ConfirmedMonitorValues::from_monitor(m));
        entry.brightness_raw = u32::from(clamped);
        if !uses_sdr_slider(m, settings) && !uses_gamma_main_slider(m, settings) {
            entry.brightness = ui_val;
            if m.brightness != ui_val || m.brightness_raw != u32::from(clamped) {
                m.brightness = ui_val;
                m.brightness_raw = u32::from(clamped);
                changed = true;
            }
        }
    }
    changed
}

/// Selects eligible `(monitor_index, monitor_key, target_brightness)` pairs for startup restore
/// or wake/hotplug auto-apply, respecting `skip_auto_apply_displays`, `disabled`, `ddc_quarantined`,
/// `disabled_ddc_displays`, and `already_applied` deduplication.
fn collect_auto_apply_targets(
    monitors: &[MonitorInfo],
    settings: &AppSettings,
    known_displays: &BTreeMap<String, u8>,
    already_applied: Option<&HashSet<String>>,
) -> Vec<(usize, String, u8)> {
    let mut targets = Vec::new();
    for (idx, m) in monitors.iter().enumerate() {
        if m.ddc_quarantined || matches_monitor_list(&settings.skip_auto_apply_displays, m) {
            continue;
        }
        if !is_controllable_brightness_monitor(m, settings) {
            continue;
        }
        let key = known_display_key(m).to_string();
        if already_applied.is_some_and(|set| set.contains(&key)) {
            continue;
        }
        let Some(saved) = lookup_known_brightness(known_displays, m) else {
            continue;
        };
        if resolve_brightness_route(m, settings, saved) == BrightnessRoute::Blocked {
            continue;
        }
        targets.push((idx, key, saved));
    }
    targets
}

fn build_ipc_error_banner_from_parts(
    code: &str,
    message: &str,
    quarantine_file: &std::path::Path,
    monitors: &[MonitorInfo],
    custom_names: &std::collections::BTreeMap<String, String>,
) -> PanelBanner {
    let q_ids = if is_quarantine_error(code, message) {
        DdcQuarantine::new(quarantine_file).monitor_ids()
    } else {
        Vec::new()
    };
    let banner_msg = if !q_ids.is_empty() {
        format_quarantine_banner_message(&q_ids, monitors, custom_names)
    } else {
        sanitize_user_error(code, message)
    };
    PanelBanner {
        severity: BannerSeverity::Error,
        message: banner_msg,
        show_retry: true,
        quarantined_monitor_ids: q_ids,
    }
}

fn build_worker_warning_banner_from_parts(
    message: &str,
    quarantine_file: &std::path::Path,
    monitors: &[MonitorInfo],
    custom_names: &std::collections::BTreeMap<String, String>,
) -> PanelBanner {
    let q_ids = if is_quarantine_warning(message) {
        DdcQuarantine::new(quarantine_file).monitor_ids()
    } else {
        Vec::new()
    };
    let banner_msg = if !q_ids.is_empty() {
        format_quarantine_banner_message(&q_ids, monitors, custom_names)
    } else {
        sanitize_user_error("worker_warning", message)
    };
    PanelBanner {
        severity: BannerSeverity::Warning,
        message: banner_msg,
        show_retry: true,
        quarantined_monitor_ids: q_ids,
    }
}

fn sanitize_user_error(code: &str, message: &str) -> String {
    match code {
        "worker_spawn_failed" => {
            "Monitor helper could not start. Click Retry to reconnect.".to_string()
        }
        "worker_disconnected" | "worker_exited" => {
            "Monitor helper disconnected. Click Retry to reconnect.".to_string()
        }
        "ddc_quarantined" => {
            "DDC/CI was paused for an unstable display to prevent crashes.".to_string()
        }
        "ddc_disabled" => "DDC/CI control is disabled for this display in Settings.".to_string(),
        _ => {
            let lower = message.to_ascii_lowercase();
            if lower.contains("0x") || lower.contains("hresult") || lower.contains("os error") {
                "Unable to communicate with a display. Click Retry to refresh.".to_string()
            } else if message.trim().is_empty() {
                "Monitor helper reported an error. Click Retry to refresh.".to_string()
            } else {
                message.trim().to_string()
            }
        }
    }
}

fn format_quarantine_banner_message(
    q_ids: &[String],
    monitors: &[MonitorInfo],
    custom_names: &std::collections::BTreeMap<String, String>,
) -> String {
    let mut names: Vec<String> = Vec::with_capacity(q_ids.len());
    for id in q_ids {
        let resolved = monitors
            .iter()
            .find(|m| &m.id == id || &m.key == id)
            .map(|m| {
                custom_names
                    .get(&m.key)
                    .or_else(|| custom_names.get(&m.id))
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(m.name.trim())
                    .to_string()
            })
            .or_else(|| {
                custom_names
                    .get(id)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "External Display".to_string());
        if !names.contains(&resolved) {
            names.push(resolved);
        }
    }
    match names.len() {
        0 => {
            "DDC/CI was paused for an unstable display. Re-enable DDC/CI to try again.".to_string()
        }
        1 => format!(
            "DDC/CI was paused for {} after a driver exit. Re-enable DDC/CI to try again.",
            names[0]
        ),
        2 => format!(
            "DDC/CI was paused for {} and {} after a driver exit. Re-enable DDC/CI to try again.",
            names[0], names[1]
        ),
        n => format!(
            "DDC/CI was paused for {}, {} and {} more display(s). Re-enable DDC/CI to try again.",
            names[0],
            names[1],
            n - 2
        ),
    }
}

impl AppState {
    fn is_dark(&self) -> bool {
        resolve_is_dark(self.settings.theme)
    }

    fn effective_backdrop(&self) -> BackdropMode {
        if self.palette.is_high_contrast {
            BackdropMode::Solid
        } else if self.is_win11 && self.settings.backdrop != BackdropMode::Solid {
            self.settings.backdrop
        } else {
            BackdropMode::Solid
        }
    }

    fn has_active_schedule(&self) -> bool {
        !self
            .lifecycle
            .is_automation_paused(self.settings.disable_on_lock_screen)
            && self.settings.adjustment_times.iter().any(|r| r.enabled)
    }

    fn has_active_light_sensor(&self) -> bool {
        !self
            .lifecycle
            .is_automation_paused(self.settings.disable_on_lock_screen)
            && self.settings.light_sensor.enabled
    }

    fn has_active_idle(&self) -> bool {
        !self
            .lifecycle
            .is_automation_paused(self.settings.disable_on_lock_screen)
            && self.settings.idle_detection_enabled
    }

    fn is_automation_paused_now(&self) -> bool {
        self.lifecycle
            .is_automation_paused(self.settings.disable_on_lock_screen)
            || (self.settings.pause_automation_in_fullscreen && query_fullscreen_active())
    }

    fn sync_media_monitor(&mut self) {
        if self.has_active_idle() && self.settings.idle_block_media {
            if self.media_monitor.is_none() {
                self.media_monitor = Some(MediaPlaybackMonitor::start());
            }
        } else {
            self.media_monitor = None;
        }
    }

    fn sync_light_sensor_worker(&mut self) {
        if self.settings.light_sensor.enabled {
            if self.light_sensor_worker.is_none() && !self.panel_hwnd.is_invalid() {
                let panel_hwnd_raw = self.panel_hwnd.0 as isize;
                self.light_sensor_worker =
                    Some(LightSensorWorker::start(Some(Box::new(move || {
                        post_app_message(panel_hwnd_raw, WM_APP_LIGHT_SENSOR);
                    }))));
            }
        } else if let Some(mut worker) = self.light_sensor_worker.take() {
            worker.shutdown();
        }
    }

    fn sync_idle_controller_config(&mut self) -> Vec<DeferredAction> {
        if !self.settings.idle_detection_enabled
            && self.idle_controller.is_dimmed()
            && let IdleDimmingAction::Restore(saved) = self.idle_controller.poll(
                0,
                false,
                self.settings.idle_timeout_minutes,
                false,
                &[],
                self.settings.idle_brightness,
            )
        {
            return self.restore_idle_brightness_snapshot(&saved);
        }
        Vec::new()
    }

    fn restore_idle_brightness_snapshot(&mut self, saved: &[(String, u8)]) -> Vec<DeferredAction> {
        let mut changed = false;
        for (id, level) in saved {
            if let Some(idx) = self.monitors.iter().position(|m| &m.id == id)
                && !self.monitors[idx].disabled
                && !matches_monitor_list(
                    &self.settings.skip_auto_apply_displays,
                    &self.monitors[idx],
                )
                && self.dispatch_brightness_route(idx, *level, true)
            {
                changed = true;
            }
        }
        if changed {
            self.update_tray_tooltip();
            vec![DeferredAction::RenderPanel, DeferredAction::RenderSettings]
        } else {
            Vec::new()
        }
    }

    fn poll_idle_dimming(&mut self) -> Vec<DeferredAction> {
        if !self.has_active_idle() {
            return Vec::new();
        }
        let idle_ms = query_idle_duration_ms().unwrap_or(0);
        let fullscreen_blocked = self.settings.idle_block_fullscreen && query_fullscreen_active();
        let media_blocked = self.settings.idle_block_media
            && self
                .media_monitor
                .as_ref()
                .is_some_and(MediaPlaybackMonitor::is_media_playing);
        let blocked = fullscreen_blocked || media_blocked;
        let snapshot: Vec<(String, u8)> = self
            .monitors
            .iter()
            .filter(|m| !m.disabled)
            .map(|m| (m.id.clone(), m.brightness))
            .collect();
        match self.idle_controller.poll(
            idle_ms,
            self.settings.idle_detection_enabled,
            self.settings.idle_timeout_minutes,
            blocked,
            &snapshot,
            self.settings.idle_brightness,
        ) {
            IdleDimmingAction::None => Vec::new(),
            IdleDimmingAction::DimMonitors(targets) => {
                let mut acts = Vec::new();
                if self.cancel_all_transitions() {
                    acts.push(DeferredAction::SyncTransitionTimer);
                }
                let mut changed = false;
                for (id, level) in targets {
                    if let Some(idx) = self.monitors.iter().position(|m| m.id == id)
                        && !self.monitors[idx].disabled
                        && self.dispatch_brightness_route(idx, level, true)
                    {
                        changed = true;
                    }
                }
                if changed {
                    self.update_tray_tooltip();
                    acts.push(DeferredAction::RenderPanel);
                    acts.push(DeferredAction::RenderSettings);
                }
                acts
            }
            IdleDimmingAction::Restore(saved) => self.restore_idle_brightness_snapshot(&saved),
        }
    }

    fn reload_localization(&mut self) {
        self.catalog = Catalog::load_for_setting(&self.settings.language);
        self.is_rtl = self.catalog.is_rtl();
        self.panel_strings = build_panel_strings(&self.catalog);
        self.tray_labels = build_tray_labels(&self.catalog);
        self.rename_dialog_strings = build_rename_dialog_strings(&self.catalog);
        if let Some(res) = self.res.as_mut() {
            let _ = res.rebuild_text_formats(self.text_scale, self.catalog.code(), self.is_rtl);
        }
        self.panel_layout_cache.invalidate();
        self.settings_layout_cache.invalidate();
    }

    fn spawn_autolaunch_update(&self, enable: bool) {
        let Some(tx) = self.autolaunch_tx.clone() else {
            return;
        };
        let panel_hwnd_raw = self.panel_hwnd.0 as isize;
        let _ = std::thread::Builder::new()
            .name("tt-autolaunch".to_string())
            .spawn(move || {
                let res = if enable {
                    autolaunch::enable_current_exe().map(|()| true)
                } else {
                    autolaunch::disable().map(|()| false)
                };
                let _ = tx.send(res.map_err(|e| e.to_string()));
                post_app_message(panel_hwnd_raw, WM_APP_AUTOLAUNCH);
            });
    }

    fn spawn_autolaunch_reconcile(&self) {
        if !self.settings.auto_launch {
            return;
        }
        let Some(tx) = self.autolaunch_tx.clone() else {
            return;
        };
        let panel_hwnd_raw = self.panel_hwnd.0 as isize;
        let _ = std::thread::Builder::new()
            .name("tt-autolaunch-reconcile".to_string())
            .spawn(move || {
                let res = match autolaunch::read_autolaunch_command(autolaunch::APP_VALUE_NAME) {
                    Ok(existing) => match std::env::current_exe() {
                        Ok(exe) => {
                            let expected = autolaunch::build_launch_command(&exe, &[]);
                            match decide_autolaunch_reconcile(existing.as_deref(), &expected) {
                                AutolaunchReconcileAction::UpToDate => Ok(true),
                                AutolaunchReconcileAction::SyncDisabled => Ok(false),
                                AutolaunchReconcileAction::RefreshPath => {
                                    autolaunch::enable_current_exe()
                                        .map(|()| true)
                                        .map_err(|e| e.to_string())
                                }
                            }
                        }
                        Err(e) => Err(format!("current_exe failed: {e}")),
                    },
                    Err(e) => Err(e.to_string()),
                };
                let _ = tx.send(res);
                post_app_message(panel_hwnd_raw, WM_APP_AUTOLAUNCH);
            });
    }

    fn request_light_sensor_poll(&self) {
        if !self.settings.light_sensor.enabled {
            return;
        }
        let kind = if self
            .settings
            .light_sensor
            .source
            .eq_ignore_ascii_case("fake")
        {
            SensorKind::Fake
        } else {
            SensorKind::Windows
        };
        if let Some(worker) = self.light_sensor_worker.as_ref() {
            let _ = worker.request_poll(kind);
        }
    }

    fn reset_light_sensor_runtime_state(&mut self) {
        self.lux_smoother.reset();
        self.last_sensor_target.clear();
        self.current_sensor_error = None;
        self.light_sensor_error_backoff_level = 0;
    }

    fn record_known_brightness(&mut self, monitor_id: &str, ui_percent: u8) {
        let Some(m) = self.monitors.iter().find(|m| m.id == monitor_id) else {
            return;
        };
        let key = known_display_key(m).to_string();
        let val = ui_percent.min(100);
        if self.known_displays.get(&key).copied() != Some(val) {
            self.known_displays.insert(key, val);
            if let Some(writer) = self.known_displays_writer.as_ref() {
                writer.schedule(self.known_displays.clone());
            }
        }
    }

    fn record_manual_brightness_override(&mut self, monitor_id: &str) {
        self.idle_controller.on_manual_brightness_change();
        if let Some(m) = self.monitors.iter().find(|m| m.id == monitor_id) {
            let level = effective_level(m, &self.settings);
            self.record_known_brightness(monitor_id, level);
        }
        if !self.settings.light_sensor.enabled {
            return;
        }
        self.manual_sensor_overrides.insert(
            monitor_id.to_string(),
            ManualSensorOverride {
                lux_at_override: self.current_lux,
                overridden_at: Instant::now(),
            },
        );
    }

    fn apply_power_source_profile(&mut self, source: PowerSource) -> Vec<DeferredAction> {
        if self.is_automation_paused_now() || self.idle_controller.is_dimmed() {
            return Vec::new();
        }
        let target = match source {
            PowerSource::Ac if self.settings.ac_brightness_profile_enabled => {
                self.settings.ac_brightness_level.min(100)
            }
            PowerSource::Battery if self.settings.battery_brightness_profile_enabled => {
                self.settings.battery_brightness_level.min(100)
            }
            _ => return Vec::new(),
        };
        // Respect active light sensor when LightSensorWithScheduleFallback is selected.
        if self.settings.light_sensor.enabled
            && self.settings.automation_priority
                == AutomationPriority::LightSensorWithScheduleFallback
        {
            return Vec::new();
        }
        let mut changed = false;
        let now = Instant::now();
        for idx in 0..self.monitors.len() {
            let id = self.monitors[idx].id.clone();
            if self.monitors[idx].ddc_quarantined
                || matches_monitor_list(
                    &self.settings.skip_auto_apply_displays,
                    &self.monitors[idx],
                )
            {
                continue;
            }
            if let Some(ov) = self.manual_sensor_overrides.get(&id)
                && now.duration_since(ov.overridden_at) < Duration::from_secs(60)
            {
                continue;
            }
            if self.dispatch_brightness_route(idx, target, true) {
                changed = true;
            }
        }
        if changed {
            self.update_tray_tooltip();
            vec![DeferredAction::RenderPanel, DeferredAction::RenderSettings]
        } else {
            Vec::new()
        }
    }

    fn handle_external_brightness_change(&mut self, hw_percent: u8) -> Vec<DeferredAction> {
        if apply_external_os_brightness(
            hw_percent,
            &self.settings,
            &mut self.monitors,
            &mut self.confirmed_monitor_values,
            &mut self.last_brightness_target,
        ) {
            self.update_tray_tooltip();
            vec![DeferredAction::RenderPanel, DeferredAction::RenderOverlay]
        } else {
            Vec::new()
        }
    }

    fn apply_known_displays_restore(
        &mut self,
        from_auto_apply_window: bool,
    ) -> Vec<DeferredAction> {
        if self.is_automation_paused_now()
            || self.idle_controller.is_dimmed()
            || self.settings.light_sensor.enabled
        {
            return Vec::new();
        }
        let targets = if from_auto_apply_window {
            let Some(win) = self.pending_auto_apply.as_ref() else {
                return Vec::new();
            };
            if win.is_expired() {
                self.pending_auto_apply = None;
                return Vec::new();
            }
            collect_auto_apply_targets(
                &self.monitors,
                &self.settings,
                &self.known_displays,
                Some(&win.applied_keys),
            )
        } else {
            collect_auto_apply_targets(&self.monitors, &self.settings, &self.known_displays, None)
        };
        if targets.is_empty() {
            return Vec::new();
        }
        let mut changed = false;
        for (idx, key, saved) in targets {
            let already_at_target = self
                .monitors
                .get(idx)
                .is_some_and(|m| effective_level(m, &self.settings) == saved);
            if already_at_target {
                if from_auto_apply_window && let Some(win) = self.pending_auto_apply.as_mut() {
                    win.applied_keys.insert(key);
                }
                continue;
            }
            if self.dispatch_brightness_route(idx, saved, true) {
                changed = true;
                if from_auto_apply_window && let Some(win) = self.pending_auto_apply.as_mut() {
                    win.applied_keys.insert(key);
                }
            }
        }
        if changed {
            self.update_tray_tooltip();
            vec![DeferredAction::RenderPanel, DeferredAction::RenderSettings]
        } else {
            Vec::new()
        }
    }

    fn handle_lifecycle_event(&mut self, event: LifecycleEvent) -> Vec<DeferredAction> {
        let was_paused = self
            .lifecycle
            .is_automation_paused(self.settings.disable_on_lock_screen);
        let directives = self.lifecycle.handle_event(
            event,
            self.settings.disable_on_lock_screen,
            self.settings.check_time_at_startup_after_sleep,
        );
        if directives.reset_idle_dimming {
            self.idle_controller.reset();
        }
        let is_paused = self
            .lifecycle
            .is_automation_paused(self.settings.disable_on_lock_screen);
        if was_paused && !is_paused {
            self.light_sensor_error_backoff_level = 0;
        }
        let mut acts = Vec::new();
        if directives.cancel_transitions && self.cancel_all_transitions() {
            acts.push(DeferredAction::SyncTransitionTimer);
        }
        if directives.cancel_wake_retries {
            self.pending_auto_apply = None;
            acts.push(DeferredAction::SyncWakeRetryTimer(None));
        } else if let Some(delay_ms) = directives.schedule_wake_retry_ms {
            acts.push(DeferredAction::SyncWakeRetryTimer(Some(delay_ms)));
        }
        if directives.sync_automation_timer {
            acts.push(DeferredAction::SyncAutomationTimer);
        }
        if directives.arm_wake_catchup {
            self.pending_wake_catchup = Some(Instant::now());
        }
        if directives.arm_auto_apply && self.settings.auto_apply_brightness {
            self.pending_auto_apply = Some(AutoApplyWindow::new());
        }
        if let Some(source) = directives.apply_power_profile {
            acts.extend(self.apply_power_source_profile(source));
        }
        if directives.trigger_refresh {
            self.refresh_or_reconnect(false);
        }
        acts
    }

    fn handle_wake_retry_timer(&mut self) -> Vec<DeferredAction> {
        let (should_refresh, next_delay_ms) = self.lifecycle.on_wake_retry_timer();
        if should_refresh {
            self.refresh_or_reconnect(false);
        }
        vec![DeferredAction::SyncWakeRetryTimer(next_delay_ms)]
    }

    fn ensure_res(&mut self) -> Option<&RenderResources> {
        if self.res.is_none() {
            self.res = RenderResources::new_with_options(
                self.text_scale,
                self.catalog.code(),
                self.is_rtl,
            )
            .ok();
        }
        self.res.as_ref()
    }

    fn drop_all_render_targets(&mut self) {
        self.panel_rt.clear();
        self.overlay_rt.clear();
        self.settings_rt.clear();
        self.intro_rt.clear();
    }

    fn release_graphics_if_idle(&mut self) {
        let any_visible = unsafe {
            IsWindowVisible(self.panel_hwnd).as_bool()
                || IsWindowVisible(self.overlay_hwnd).as_bool()
                || IsWindowVisible(self.settings_hwnd).as_bool()
                || IsWindowVisible(self.intro_hwnd).as_bool()
        };
        if !any_visible {
            self.drop_all_render_targets();
            self.res = None;
        }
    }

    fn modal_dialog_context(&self) -> ModalDialogContext {
        ModalDialogContext {
            owner: self.settings_hwnd,
            palette: self.palette,
            is_win11: self.is_win11,
            is_rtl: self.is_rtl,
            text_scale: self.text_scale,
        }
    }

    fn refresh_palette(&mut self) -> Vec<DeferredAction> {
        self.accent_rgb = read_windows_accent_color();
        self.palette = if is_high_contrast_active() {
            build_high_contrast_palette()
        } else {
            build_palette(self.is_dark(), self.accent_rgb)
        };
        if let Some(tray) = self.tray.as_mut() {
            tray.update_theme(taskbar_uses_dark_theme());
        }
        vec![DeferredAction::RefreshDwmOnVisible]
    }

    fn reload_system_metrics_and_theme_masked(
        &mut self,
        mask: SettingRefreshMask,
    ) -> Vec<DeferredAction> {
        if mask.is_empty() {
            return Vec::new();
        }
        if mask.shell_geometry {
            TASKBAR_RECT_CACHE.refresh();
            self.refresh_tray_icon_rect();
        }

        let mut scale_changed = false;
        if mask.text_scale {
            let next_scale = read_text_scale_factor();
            scale_changed = (next_scale - self.text_scale).abs() > 0.001;
            if scale_changed {
                self.text_scale = next_scale;
            }
        }

        let mut locale_changed = false;
        if mask.locale && self.settings.language.eq_ignore_ascii_case("system") {
            let resolved_code = tt_i18n::resolve_active_language(&self.settings.language);
            if resolved_code != self.catalog.code() {
                let next_catalog = Catalog::load(resolved_code);
                let next_rtl = next_catalog.is_rtl();
                self.catalog = next_catalog;
                self.is_rtl = next_rtl;
                self.panel_strings = build_panel_strings(&self.catalog);
                self.tray_labels = build_tray_labels(&self.catalog);
                self.rename_dialog_strings = build_rename_dialog_strings(&self.catalog);
                locale_changed = true;
            }
        }

        if scale_changed || locale_changed {
            if let Some(res) = self.res.as_mut() {
                let _ = res.rebuild_text_formats(self.text_scale, self.catalog.code(), self.is_rtl);
            }
            self.panel_layout_cache.invalidate();
            self.settings_layout_cache.invalidate();
        }

        let mut palette_changed = false;
        if mask.theme {
            self.accent_rgb = read_windows_accent_color();
            let next_palette = if is_high_contrast_active() {
                build_high_contrast_palette()
            } else {
                build_palette(self.is_dark(), self.accent_rgb)
            };
            if let Some(tray) = self.tray.as_mut() {
                tray.update_theme(taskbar_uses_dark_theme());
            }
            if next_palette != self.palette {
                self.palette = next_palette;
                palette_changed = true;
            }
        }

        let mut acts = Vec::new();
        if palette_changed {
            acts.push(DeferredAction::RefreshDwmOnVisible);
        }
        if scale_changed || locale_changed {
            acts.push(DeferredAction::ResizePanelIfVisible);
            acts.push(DeferredAction::ResizeIntroIfVisible);
            acts.push(DeferredAction::ResizeOverlayIfVisible);
        }
        if scale_changed || locale_changed || palette_changed {
            acts.push(DeferredAction::RenderPanel);
            acts.push(DeferredAction::RenderSettings);
            acts.push(DeferredAction::RenderIntro);
            acts.push(DeferredAction::RenderOverlay);
        }
        acts
    }

    fn apply_language_change(&mut self, next_lang: String) -> Vec<DeferredAction> {
        self.settings.language = next_lang;
        self.reload_localization();
        self.save_settings();
        vec![
            DeferredAction::ResizePanelIfVisible,
            DeferredAction::ResizeIntroIfVisible,
            DeferredAction::ResizeOverlayIfVisible,
            DeferredAction::RenderPanel,
            DeferredAction::RenderSettings,
            DeferredAction::RenderIntro,
            DeferredAction::RenderOverlay,
        ]
    }

    fn settings_client_dip(&self) -> (f32, f32) {
        if self.settings_hwnd.0.is_null() {
            return (SETTINGS_WIDTH_DIP, SETTINGS_HEIGHT_DIP);
        }
        let mut rc = RECT::default();
        let ok = unsafe { GetClientRect(self.settings_hwnd, &mut rc).is_ok() };
        if !ok || rc.right <= rc.left || rc.bottom <= rc.top {
            return (SETTINGS_WIDTH_DIP, SETTINGS_HEIGHT_DIP);
        }
        let scale = (window_dpi(self.settings_hwnd) / 96.0).max(0.5);
        let w = ((rc.right - rc.left) as f32 / scale).max(MIN_SETTINGS_WIDTH_DIP);
        let h = ((rc.bottom - rc.top) as f32 / scale).max(MIN_SETTINGS_HEIGHT_DIP);
        (w, h)
    }

    fn worker_config(&self) -> WorkerConfig {
        WorkerConfig::from_settings(&self.settings, self.lid_closed)
    }

    fn sync_worker_config(&self) {
        if let Some(ipc) = self.ipc.as_ref() {
            ipc.apply_worker_config(self.worker_config());
        }
    }

    fn refresh_or_reconnect(&self, full: bool) {
        if let Some(ipc) = self.ipc.as_ref()
            && !ipc.restart_if_disconnected()
        {
            if full {
                ipc.refresh_all();
            } else {
                ipc.refresh();
            }
        }
    }

    fn send_tray_update_now(&mut self) {
        let vis = self.panel_visible_monitors();
        if let Some(tray) = self.tray.as_mut() {
            let tip = format_tray_tooltip(&vis, &self.settings, false);
            let avg = average_tray_brightness(&vis, &self.settings);
            let dark_taskbar = taskbar_uses_dark_theme();
            tray.update(&tip, &self.settings.tray_icon_style, avg, dark_taskbar);
        }
    }

    fn request_tray_update(&mut self, immediate: bool) {
        let was_armed = self.tray_limiter.timer_armed;
        match self.tray_limiter.request(Instant::now(), immediate) {
            TrayRateAction::SendNow => {
                if was_armed && !self.panel_hwnd.0.is_null() {
                    unsafe {
                        let _ = KillTimer(self.panel_hwnd, TIMER_TRAY_FLUSH);
                    }
                }
                self.send_tray_update_now();
            }
            TrayRateAction::ScheduleTimer(delay_ms) => {
                if !self.panel_hwnd.0.is_null() {
                    unsafe {
                        let _ = SetTimer(self.panel_hwnd, TIMER_TRAY_FLUSH, delay_ms, None);
                    }
                }
            }
            TrayRateAction::Defer => {}
        }
    }

    fn flush_tray_update_on_timer(&mut self) {
        if !self.panel_hwnd.0.is_null() {
            unsafe {
                let _ = KillTimer(self.panel_hwnd, TIMER_TRAY_FLUSH);
            }
        }
        if self.tray_limiter.on_timer_fired(Instant::now()) {
            self.send_tray_update_now();
        }
    }

    fn update_tray_tooltip(&mut self) {
        self.request_tray_update(true);
    }

    fn ensure_confirmed_snapshot(&mut self, index: usize) {
        if let Some(m) = self.monitors.get(index) {
            self.confirmed_monitor_values
                .entry(m.id.clone())
                .or_insert_with(|| ConfirmedMonitorValues::from_monitor(m));
        }
    }

    fn rollback_monitor_optimistic_state(&mut self, monitor_id: &str) -> bool {
        rollback_monitor_state(
            monitor_id,
            &mut self.monitors,
            &self.confirmed_monitor_values,
            &mut self.last_brightness_target,
            &mut self.last_feature_target,
        )
    }

    fn build_ipc_error_banner(&self, code: &str, message: &str) -> PanelBanner {
        build_ipc_error_banner_from_parts(
            code,
            message,
            &self.storage_paths.quarantine_file(),
            &self.monitors,
            &self.settings.custom_names,
        )
    }

    fn build_worker_warning_banner(&self, message: &str) -> PanelBanner {
        build_worker_warning_banner_from_parts(
            message,
            &self.storage_paths.quarantine_file(),
            &self.monitors,
            &self.settings.custom_names,
        )
    }

    fn dispatch_brightness_route(&mut self, index: usize, ui_percent: u8, send_ipc: bool) -> bool {
        let Some(m) = self.monitors.get(index) else {
            return false;
        };
        let route = resolve_brightness_route(m, &self.settings, ui_percent);
        let id = m.id.clone();
        match route {
            BrightnessRoute::Blocked => false,
            BrightnessRoute::Sdr(pct) => {
                self.ensure_confirmed_snapshot(index);
                if let Some(m) = self.monitors.get_mut(index) {
                    m.brightness = pct;
                    m.sdr_white_level_nits = Some(percent_to_sdr_nits(pct));
                }
                self.last_brightness_target
                    .insert((id.clone(), BrightnessChannel::Sdr), (Instant::now(), pct));
                if send_ipc && let Some(ipc) = self.ipc.as_ref() {
                    ipc.set_sdr_white_level(id, pct);
                }
                true
            }
            BrightnessRoute::Gamma(pct) => {
                self.ensure_confirmed_snapshot(index);
                if let Some(m) = self.monitors.get_mut(index) {
                    m.brightness = pct;
                    m.gamma_brightness = Some(pct);
                }
                self.last_brightness_target.insert(
                    (id.clone(), BrightnessChannel::Gamma),
                    (Instant::now(), pct),
                );
                if send_ipc && let Some(ipc) = self.ipc.as_ref() {
                    ipc.set_gamma_brightness(id, pct);
                }
                true
            }
            BrightnessRoute::Hardware { hw, gamma } => {
                self.ensure_confirmed_snapshot(index);
                let clamped = ui_percent.min(100);
                if let Some(m) = self.monitors.get_mut(index) {
                    m.brightness = clamped;
                    if let Some(g) = gamma {
                        m.gamma_brightness = Some(g);
                    }
                }
                let now = Instant::now();
                self.last_brightness_target
                    .insert((id.clone(), BrightnessChannel::Hardware), (now, hw));
                if let Some(g) = gamma {
                    self.last_brightness_target
                        .insert((id.clone(), BrightnessChannel::Gamma), (now, g));
                }
                if send_ipc && let Some(ipc) = self.ipc.as_ref() {
                    ipc.set_brightness(id.clone(), hw);
                    if let Some(g) = gamma {
                        ipc.set_gamma_brightness(id, g);
                    }
                }
                true
            }
        }
    }

    fn send_monitor_brightness(&mut self, index: usize, ui_percent: u8) {
        let _ = self.dispatch_brightness_route(index, ui_percent, true);
    }

    fn panel_visible_indices(&self) -> Vec<usize> {
        filter_visible_monitor_indices(&self.monitors, &self.settings, self.lid_closed)
    }

    fn monitor_index_by_id(&self, id: &str) -> Option<usize> {
        self.monitors.iter().position(|m| m.id == id)
    }

    fn active_settings_warning(&self) -> Option<&str> {
        self.settings_save_warning
            .as_deref()
            .or(self.settings_load_warning.as_deref())
            .or(self.autolaunch_warning.as_deref())
    }

    fn panel_visible_monitors(&self) -> Vec<MonitorInfo> {
        self.panel_visible_indices()
            .into_iter()
            .filter_map(|i| self.monitors.get(i).cloned())
            .collect()
    }

    fn panel_layout_cached(&mut self) -> (&PanelLayout, &[usize]) {
        let width = panel_width_for_text_scale(self.text_scale);
        let (indices, layout) = self.panel_layout_cache.get_or_compute_with_options(
            width,
            &self.monitors,
            &self.expanded_features,
            &self.settings,
            self.lid_closed,
            self.panel_banner.as_ref(),
            self.text_scale,
            self.panel_max_height_dip,
            self.panel_scroll_y,
            self.is_rtl,
        );
        (layout, indices)
    }

    fn hotkey_capture_row_index(&self) -> Option<usize> {
        match self.hotkey_capture.as_ref()? {
            HotkeyCaptureState::Existing { index, .. } => Some(*index),
            HotkeyCaptureState::NewDraft(_) => Some(self.settings.hotkeys.len()),
        }
    }

    fn pending_hotkey_draft(&self) -> Option<&HotkeyBinding> {
        match self.hotkey_capture.as_ref()? {
            HotkeyCaptureState::NewDraft(draft) => Some(draft),
            HotkeyCaptureState::Existing { .. } => None,
        }
    }

    fn hotkey_conflict_flags(&self) -> Vec<bool> {
        let capturing = self.hotkey_capture_row_index();
        let mut flags: Vec<bool> = self
            .settings
            .hotkeys
            .iter()
            .enumerate()
            .map(|(i, _)| {
                if capturing == Some(i) {
                    false
                } else {
                    self.hotkey_statuses
                        .get(i)
                        .copied()
                        .is_some_and(HotkeyRegStatus::has_conflict)
                }
            })
            .collect();
        if self.pending_hotkey_draft().is_some() {
            flags.push(false);
        }
        flags
    }

    fn cancel_hotkey_capture(&mut self) -> bool {
        let Some(cap) = self.hotkey_capture.take() else {
            return false;
        };
        if let HotkeyCaptureState::Existing {
            index,
            previous_accelerator,
        } = cap
            && let Some(hk) = self.settings.hotkeys.get_mut(index)
        {
            hk.accelerator = previous_accelerator;
        }
        self.settings_layout_cache.invalidate();
        true
    }

    fn commit_hotkey_capture(&mut self, accel: String) -> bool {
        let Some(cap) = self.hotkey_capture.take() else {
            return false;
        };
        match cap {
            HotkeyCaptureState::Existing { index, .. } => {
                if let Some(hk) = self.settings.hotkeys.get_mut(index) {
                    hk.accelerator = accel;
                }
            }
            HotkeyCaptureState::NewDraft(mut draft) => {
                draft.accelerator = accel;
                self.settings.hotkeys.push(draft);
                self.hotkey_statuses.push(HotkeyRegStatus::Registered);
            }
        }
        self.settings_layout_cache.invalidate();
        self.save_settings();
        true
    }

    fn settings_layout_cached(&mut self) -> &SettingsLayout {
        let (w, h) = self.settings_client_dip();
        let has_warning = self.active_settings_warning().is_some();
        let conflicts = self.hotkey_conflict_flags();
        let hotkey_count =
            self.settings.hotkeys.len() + usize::from(self.pending_hotkey_draft().is_some());
        let monitors_empty_reason =
            classify_monitors_tab_empty_state(&self.monitors, &self.settings);
        let monitors_quarantined: Vec<bool> =
            self.monitors.iter().map(|m| m.ddc_quarantined).collect();
        let expanded_rules: Vec<bool> = (0..self.settings.adjustment_times.len())
            .map(|i| self.expanded_time_rules.contains(&i))
            .collect();
        let mut time_rule_monitor_overrides =
            Vec::with_capacity(self.settings.adjustment_times.len() * self.monitors.len());
        for rule in &self.settings.adjustment_times {
            for mon in &self.monitors {
                let has_override = rule.individual_monitors.contains_key(&mon.key)
                    || rule.individual_monitors.contains_key(&mon.id);
                time_rule_monitor_overrides.push(has_override);
            }
        }
        self.settings_layout_cache.get_or_compute_with_time_flags(
            w,
            h,
            self.settings_tab,
            self.monitors.len(),
            monitors_empty_reason,
            &monitors_quarantined,
            self.settings.adjustment_times.len(),
            &expanded_rules,
            &time_rule_monitor_overrides,
            self.settings.check_time_at_startup_after_sleep,
            self.settings.idle_detection_enabled,
            hotkey_count,
            &conflicts,
            self.settings_scroll_y,
            self.settings_sidebar_scroll_y,
            self.reset_confirm_pending,
            has_warning,
            self.text_scale,
            self.is_rtl,
            self.language_dropdown_open,
        )
    }

    fn save_settings(&mut self) {
        if self.settings_save_blocked {
            if self.settings_load_warning.is_none() {
                self.settings_load_warning = Some(
                    "Auto-save is paused because settings.json could not be safely backed up."
                        .to_string(),
                );
            }
            return;
        }
        if let Some(writer) = self.settings_writer.as_ref() {
            writer.enqueue(self.settings.clone());
            return;
        }
        match save_settings(&default_settings_path(), &self.settings) {
            Ok(()) => {
                self.settings_save_warning = None;
            }
            Err(err) => {
                default_logger().error("tt-app", &format!("failed to save settings.json: {err}"));
                self.settings_save_warning = Some(format!("Failed to save settings: {err}"));
            }
        }
    }

    fn drain_settings_save_results(&mut self) -> bool {
        let mut changed = false;
        let mut results = Vec::new();
        if let Some(rx) = self.settings_save_rx.as_ref() {
            while let Ok(res) = rx.try_recv() {
                results.push(res);
            }
        }
        for res in results {
            let next_warning = match res {
                Ok(()) => None,
                Err(err) => {
                    default_logger()
                        .error("tt-app", &format!("failed to save settings.json: {err}"));
                    Some(format!("Failed to save settings: {err}"))
                }
            };
            if self.settings_save_warning != next_warning {
                self.settings_save_warning = next_warning;
                changed = true;
            }
        }
        changed
    }

    fn drain_autolaunch_results(&mut self) -> bool {
        let mut changed = false;
        let mut results = Vec::new();
        if let Some(rx) = self.autolaunch_rx.as_ref() {
            while let Ok(res) = rx.try_recv() {
                results.push(res);
            }
        }
        for res in results {
            match res {
                Ok(enabled) => {
                    if self.autolaunch_warning.take().is_some() {
                        changed = true;
                    }
                    if self.settings.auto_launch != enabled {
                        self.settings.auto_launch = enabled;
                        self.save_settings();
                        changed = true;
                    }
                }
                Err(err) => {
                    default_logger()
                        .error("tt-app", &format!("failed to update auto-launch: {err}"));
                    self.autolaunch_warning =
                        Some(format!("Failed to update Windows startup setting: {err}"));
                    changed = true;
                }
            }
        }
        if changed {
            self.settings_layout_cache.invalidate();
        }
        changed
    }

    fn ensure_render_resources(&mut self) {
        if self.res.is_none() {
            self.res = RenderResources::new_with_options(
                self.text_scale,
                self.catalog.code(),
                self.is_rtl,
            )
            .ok();
        }
    }

    fn schedule_a11y_sync(&mut self, kind: A11yWindowKind) {
        let target_hwnd = match kind {
            A11yWindowKind::Panel => self.panel_hwnd,
            A11yWindowKind::Settings => self.settings_hwnd,
            A11yWindowKind::Overlay => self.overlay_hwnd,
            A11yWindowKind::Intro => self.intro_hwnd,
        };
        if !should_sync_a11y(unsafe { IsWindowVisible(target_hwnd).as_bool() }) {
            return;
        }
        if self.a11y_dirty.mark_dirty(kind) && (self.panel_hwnd.0 as isize) != 0 {
            unsafe {
                let _ = PostMessageW(
                    self.panel_hwnd,
                    WM_APP_A11Y_REFRESH,
                    kind.to_wparam(),
                    LPARAM(0),
                );
            }
        }
    }

    fn invalidate_window(hwnd: HWND) {
        if !hwnd.0.is_null() && unsafe { IsWindowVisible(hwnd).as_bool() } {
            unsafe {
                let _ = InvalidateRect(hwnd, None, false);
            }
        }
    }

    /// Requests a coalesced visual-only repaint via `WM_PAINT` without scheduling a UIA tree rebuild.
    fn invalidate_panel(&self) {
        Self::invalidate_window(self.panel_hwnd);
    }

    /// Requests a coalesced visual-only repaint via `WM_PAINT` without scheduling a UIA tree rebuild.
    fn invalidate_settings(&self) {
        Self::invalidate_window(self.settings_hwnd);
    }

    /// Requests a coalesced visual-only repaint via `WM_PAINT` without scheduling a UIA tree rebuild.
    fn invalidate_intro(&self) {
        Self::invalidate_window(self.intro_hwnd);
    }

    /// Requests a coalesced visual-only repaint via `WM_PAINT` without scheduling a UIA tree rebuild.
    fn invalidate_overlay(&self) {
        Self::invalidate_window(self.overlay_hwnd);
    }

    /// Requests a coalesced repaint via `WM_PAINT` and schedules a deferred UIA refresh for Panel.
    fn request_panel_repaint(&mut self) {
        self.invalidate_panel();
        self.schedule_a11y_sync(A11yWindowKind::Panel);
    }

    /// Requests a coalesced repaint via `WM_PAINT` and schedules a deferred UIA refresh for Settings.
    fn request_settings_repaint(&mut self) {
        self.invalidate_settings();
        self.schedule_a11y_sync(A11yWindowKind::Settings);
    }

    /// Requests a coalesced repaint via `WM_PAINT` and schedules a deferred UIA refresh for Intro.
    fn request_intro_repaint(&mut self) {
        self.invalidate_intro();
        self.schedule_a11y_sync(A11yWindowKind::Intro);
    }

    /// Requests a coalesced repaint via `WM_PAINT` and schedules a deferred UIA refresh for Overlay.
    fn request_overlay_repaint(&mut self) {
        self.invalidate_overlay();
        self.schedule_a11y_sync(A11yWindowKind::Overlay);
    }

    fn render_panel(&mut self) {
        self.paint_panel();
        self.schedule_a11y_sync(A11yWindowKind::Panel);
    }

    fn paint_panel(&mut self) {
        if !unsafe { IsWindowVisible(self.panel_hwnd).as_bool() } {
            return;
        }
        self.ensure_render_resources();
        let dpi = window_dpi(self.panel_hwnd);
        let backdrop_transparent = self.effective_backdrop() != BackdropMode::Solid;
        let hw = self.settings.hardware_rendering;

        let _ = self.panel_layout_cached();
        let Some((visible_indices, layout)) = self.panel_layout_cache.cached() else {
            return;
        };
        let Some(res) = self.res.as_ref() else {
            return;
        };
        let active_slider = self
            .panel_active_slider
            .as_ref()
            .map(|(id, kind)| (id.as_str(), *kind));
        let pressed = self.panel_pressed.active_hit().unwrap_or(&PanelHit::None);
        let state = PanelRenderState {
            monitors: &self.monitors,
            visible_indices: Some(visible_indices),
            settings: &self.settings,
            worker_status: self.worker_status,
            expanded_features: &self.expanded_features,
            hovered: &self.panel_hover,
            pressed,
            focused: &self.panel_focus,
            keyboard_focus_visible: self.keyboard_focus_visible,
            tooltip_dismissed_for: self.panel_tooltip_dismissed_for.as_ref(),
            active_slider,
            backdrop_transparent,
            rounded_clip: self.is_win11 && !backdrop_transparent,
            banner: self.panel_banner.as_ref(),
            strings: &self.panel_strings,
        };
        unsafe {
            draw_d2d_frame(
                &mut self.panel_rt,
                res,
                self.panel_hwnd,
                dpi,
                hw,
                |base, brushes| {
                    draw_brightness_panel(base, res, brushes, &self.palette, &state, layout);
                },
            );
        }
    }

    fn paint_overlay(&mut self) {
        if !unsafe { IsWindowVisible(self.overlay_hwnd).as_bool() } {
            return;
        }
        let visible = self.panel_visible_monitors();
        if visible.is_empty() {
            unsafe {
                let _ = KillTimer(self.overlay_hwnd, TIMER_OVERLAY_HIDE);
                let _ = ShowWindow(self.overlay_hwnd, SW_HIDE);
            }
            self.overlay_rt.clear();
            return;
        }
        self.ensure_render_resources();
        let dpi = window_dpi(self.overlay_hwnd);
        let classic = self.settings.overlay_style == OverlayStyle::Classic;
        let text_scale = self.text_scale;
        let (width, height) = overlay_dimensions(visible.len(), classic, text_scale);
        let hw = self.settings.hardware_rendering;
        let Some(res) = self.res.as_ref() else {
            return;
        };
        unsafe {
            draw_d2d_frame(
                &mut self.overlay_rt,
                res,
                self.overlay_hwnd,
                dpi,
                hw,
                |base, brushes| {
                    draw_overlay_with_rtl(
                        base,
                        res,
                        brushes,
                        &self.palette,
                        &visible,
                        &self.settings,
                        width,
                        height,
                        classic,
                        self.is_rtl,
                        text_scale,
                    );
                },
            );
        }
    }

    fn render_settings(&mut self) {
        self.paint_settings();
        self.schedule_a11y_sync(A11yWindowKind::Settings);
    }

    fn paint_settings(&mut self) {
        if !unsafe { IsWindowVisible(self.settings_hwnd).as_bool() } {
            return;
        }
        self.ensure_render_resources();
        let dpi = window_dpi(self.settings_hwnd);
        let backdrop_transparent = self.effective_backdrop() != BackdropMode::Solid;
        let hw = self.settings.hardware_rendering;
        let capturing_hotkey = self.hotkey_capture_row_index();
        let _ = self.settings_layout_cached();
        let Some(layout) = self.settings_layout_cache.cached() else {
            return;
        };
        let Some(res) = self.res.as_ref() else {
            return;
        };
        let (u_status, u_btn, u_prog, u_enabled) = match &self.update_status {
            UpdateStatus::Idle => (
                String::new(),
                self.panel_strings.check_updates_label.to_string(),
                None,
                true,
            ),
            UpdateStatus::Checking => {
                let lbl = self.catalog.t("TT_UPDATE_CHECKING").to_string();
                (lbl.clone(), lbl, None, false)
            }
            UpdateStatus::UpToDate { current } => (
                format!("{} (v{current})", self.panel_strings.up_to_date_label),
                self.panel_strings.check_updates_label.to_string(),
                None,
                true,
            ),
            UpdateStatus::Available { manifest } => (
                format!(
                    "{} v{}",
                    self.panel_strings.update_available_label, manifest.version
                ),
                self.catalog.t("TT_UPDATE_DOWNLOAD_INSTALL").to_string(),
                None,
                true,
            ),
            UpdateStatus::Downloading { version, percent } => {
                let pct_s = percent.to_string();
                (
                    self.catalog.t_fmt(
                        "TT_UPDATE_DOWNLOADING",
                        &[("version", version.as_str()), ("percent", pct_s.as_str())],
                    ),
                    format!("{percent}%"),
                    Some(*percent),
                    false,
                )
            }
            UpdateStatus::ReadyToInstall { version, .. } => (
                self.catalog
                    .t_fmt("TT_UPDATE_INSTALLING", &[("version", version.as_str())]),
                self.catalog.t("TT_UPDATE_RESTARTING").to_string(),
                Some(100),
                false,
            ),
            UpdateStatus::Error(err) => (
                self.catalog
                    .t_fmt("TT_UPDATE_ERROR", &[("error", err.as_str())]),
                self.panel_strings.check_updates_label.to_string(),
                None,
                true,
            ),
        };
        let settings_warning = self
            .settings_save_warning
            .as_deref()
            .or(self.settings_load_warning.as_deref())
            .or(self.autolaunch_warning.as_deref());
        let pending_hotkey_draft = match self.hotkey_capture.as_ref() {
            Some(HotkeyCaptureState::NewDraft(draft)) => Some(draft),
            _ => None,
        };
        let state = SettingsRenderState {
            settings: &self.settings,
            monitors: &self.monitors,
            active_tab: self.settings_tab,
            self_mem: self.self_mem,
            worker_mem: self.worker_mem,
            worker_status: self.worker_status,
            current_lux: self.current_lux,
            current_sensor_error: self.current_sensor_error.as_ref(),
            hovered: self.settings_hover,
            pressed: self
                .settings_pressed
                .active_hit()
                .copied()
                .unwrap_or(SettingsHit::None),
            focused: self.settings_focus,
            keyboard_focus_visible: self.keyboard_focus_visible,
            backdrop_transparent,
            strings: &self.panel_strings,
            update: UpdateViewState {
                app_version: APP_VERSION,
                storage_path: &self.storage_label,
                status_text: &u_status,
                button_label: &u_btn,
                progress: u_prog,
                action_enabled: u_enabled,
            },
            report_status: self.report_status.as_deref(),
            settings_warning,
            capturing_hotkey,
            pending_hotkey_draft,
            hotkey_statuses: &self.hotkey_statuses,
            dragging_monitor: self.monitor_drag_source,
            drag_insert_index: self.monitor_drag_target,
        };
        unsafe {
            draw_d2d_frame(
                &mut self.settings_rt,
                res,
                self.settings_hwnd,
                dpi,
                hw,
                |base, brushes| {
                    draw_settings_window(base, res, brushes, &self.palette, &state, layout);
                },
            );
        }
    }

    fn compute_panel_rect(&mut self) -> (HWND, i32, i32, i32, i32) {
        let dpi = window_dpi(self.panel_hwnd);
        let scale = dpi / 96.0;

        let mut cursor = POINT::default();
        let (work, mon) = unsafe {
            let _ = GetCursorPos(&mut cursor);
            let hmon = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(hmon, &mut mi);
            (mi.rcWork, mi.rcMonitor)
        };
        let work_h_dip = ((work.bottom - work.top) as f32 / scale - 24.0).max(160.0);
        self.panel_max_height_dip = Some(work_h_dip);

        let (layout, _) = self.panel_layout_cached();
        let layout_width = layout.width;
        let layout_height = layout.height;
        self.panel_scroll_y = layout.scroll_y;
        let w = (layout_width * scale).round() as i32;
        let h = (layout_height * scale).round() as i32;
        let gap = self
            .settings
            .override_taskbar_gap
            .map(|g| (g as f32 * scale).round() as i32)
            .unwrap_or_else(|| (12.0 * scale).round() as i32);

        let pos_override = self.settings.override_taskbar_position.as_deref();
        let (x, y) = match pos_override {
            Some("top") => ((work.right - w - gap).max(work.left + gap), work.top + gap),
            Some("left") => (work.left + gap, (work.bottom - h - gap).max(work.top + gap)),
            Some("right") => (
                (work.right - w - gap).max(work.left + gap),
                (work.bottom - h - gap).max(work.top + gap),
            ),
            Some("bottom") => (
                (work.right - w - gap).max(work.left + gap),
                (work.bottom - h - gap).max(work.top + gap),
            ),
            _ => {
                let x = if work.left > mon.left {
                    work.left + gap
                } else {
                    (work.right - w - gap).max(work.left + gap)
                };
                let y = if work.top > mon.top {
                    work.top + gap
                } else {
                    (work.bottom - h - gap).max(work.top + gap)
                };
                (x, y)
            }
        };
        (self.panel_hwnd, x, y, w, h)
    }

    fn compute_overlay_rect(&self) -> Option<(HWND, i32, i32, i32, i32, u32)> {
        if should_suppress_overlay(self.settings.disable_overlay, query_fullscreen_active()) {
            return None;
        }
        let visible = self.panel_visible_monitors();
        if visible.is_empty() {
            return None;
        }
        let classic = self.settings.overlay_style == OverlayStyle::Classic;
        let (width_dip, height_dip) = overlay_dimensions(visible.len(), classic, self.text_scale);
        unsafe {
            let mut cursor = POINT::default();
            let _ = GetCursorPos(&mut cursor);
            let hmon = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
            let mut dpi_x = 0u32;
            let mut dpi_y = 0u32;
            let dpi = if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
                && dpi_x > 0
            {
                dpi_x as f32
            } else {
                window_dpi(self.overlay_hwnd)
            };
            let scale = dpi / 96.0;
            let w = (width_dip * scale).round() as i32;
            let h = (height_dip * scale).round() as i32;
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(hmon, &mut mi);
            let work = mi.rcWork;
            let gap = (20.0 * scale).round() as i32;
            let (x, y) = compute_overlay_position(work, w, h, gap);
            let timeout = self
                .settings
                .overlay_timeout_ms
                .max(800)
                .min(u32::MAX as u64) as u32;
            Some((self.overlay_hwnd, x, y, w, h, timeout))
        }
    }

    fn update_memory_stats(&mut self) -> bool {
        let new_self = current_process_memory();
        let new_worker = self.ipc.as_ref().and_then(|c| {
            let pid = c.worker_pid();
            if pid > 0 {
                process_memory_by_pid(pid)
            } else {
                None
            }
        });
        let unchanged =
            memory_stats_pair_display_eq(self.self_mem, self.worker_mem, new_self, new_worker);
        self.self_mem = new_self;
        self.worker_mem = new_worker;
        !unchanged
    }

    fn restart_ipc(&mut self) {
        if let Some(old) = self.ipc.take() {
            if let Some(reaper) = self.ipc_reaper.as_ref() {
                reaper.retire(old);
            } else {
                old.shutdown();
            }
        }
        self.worker_status = if self.settings.use_mock_monitors {
            WorkerStatus::Mock
        } else {
            WorkerStatus::Connecting
        };
        let cfg = self.worker_config();
        let client = IpcClient::start(self.panel_hwnd, self.settings.use_mock_monitors, cfg);
        self.ipc = Some(client);
    }

    fn drain_ipc(&mut self) -> Vec<DeferredAction> {
        let mut msgs = Vec::new();
        if let Some(ipc) = self.ipc.as_ref() {
            while let Some(m) = ipc.try_recv() {
                msgs.push(m);
            }
        }
        let mut need_panel_repaint = false;
        let mut need_resize = false;
        let mut need_tooltip = false;
        let mut got_monitors = false;

        for msg in msgs {
            match msg {
                IpcMessage::StatusChanged(s) => {
                    self.worker_status = s;
                    if s == WorkerStatus::Disconnected && self.panel_banner.is_none() {
                        self.panel_banner = Some(PanelBanner {
                            severity: BannerSeverity::Error,
                            message: sanitize_user_error("worker_disconnected", ""),
                            show_retry: true,
                            quarantined_monitor_ids: Vec::new(),
                        });
                        need_resize = true;
                    } else if s == WorkerStatus::Live
                        && let Some(ref b) = self.panel_banner
                        && b.quarantined_monitor_ids.is_empty()
                        && b.severity == BannerSeverity::Error
                    {
                        self.panel_banner = None;
                        need_resize = true;
                    }
                    need_panel_repaint = true;
                }
                IpcMessage::Monitors(mut list) => {
                    let gamma_restores =
                        merge_refreshed_monitors(&self.monitors, &mut list, &self.settings);
                    sort_monitors_for_settings(
                        &mut list,
                        self.settings.sort_by_windows_layout,
                        &self.settings.display_order,
                    );
                    let count_changed = list.len() != self.monitors.len();
                    self.confirmed_monitor_values = list
                        .iter()
                        .map(|m| (m.id.clone(), ConfirmedMonitorValues::from_monitor(m)))
                        .collect();
                    self.monitors = list;
                    if let Some(ipc) = self.ipc.as_ref() {
                        let now = Instant::now();
                        for (id, g) in gamma_restores {
                            self.last_brightness_target
                                .insert((id.clone(), BrightnessChannel::Gamma), (now, g));
                            ipc.set_gamma_brightness(id, g);
                        }
                    }
                    self.panel_layout_cache.invalidate();
                    self.settings_layout_cache.invalidate();
                    TASKBAR_RECT_CACHE.refresh();
                    self.refresh_tray_icon_rect();
                    got_monitors = true;
                    need_panel_repaint = true;
                    need_tooltip = true;
                    if count_changed {
                        need_resize = true;
                    }
                }
                IpcMessage::BrightnessUpdated {
                    id,
                    value,
                    raw,
                    channel,
                } => {
                    let is_dragging =
                        self.panel_active_slider
                            .as_ref()
                            .is_some_and(|(drag_id, kind)| {
                                drag_id == &id
                                    && matches!(
                                        (channel, kind),
                                        (
                                            BrightnessChannel::Hardware | BrightnessChannel::Gamma,
                                            SliderKind::Brightness
                                        ) | (
                                            BrightnessChannel::Sdr,
                                            SliderKind::Brightness | SliderKind::Sdr
                                        )
                                    )
                            });
                    if apply_brightness_echo(
                        &id,
                        value,
                        raw,
                        channel,
                        is_dragging,
                        &self.settings,
                        &mut self.monitors,
                        &mut self.confirmed_monitor_values,
                        &mut self.last_brightness_target,
                    ) {
                        need_panel_repaint = true;
                        need_tooltip = true;
                    }
                }
                IpcMessage::FeatureUpdated {
                    id,
                    code,
                    value,
                    max,
                } => {
                    let pct = match code {
                        0x12 => Some(value.min(100) as u8),
                        0x62 => Some(
                            ((value as f32 / max.max(1) as f32) * 100.0)
                                .round()
                                .clamp(0.0, 100.0) as u8,
                        ),
                        _ => None,
                    };
                    let suppress = if let Some(p) = pct {
                        let key = (id.clone(), code);
                        match self.last_feature_target.get(&key).copied() {
                            Some((_, target)) if p == target => {
                                self.last_feature_target.remove(&key);
                                false
                            }
                            Some((ts, _)) if ts.elapsed() < Duration::from_millis(1500) => true,
                            Some(_) => {
                                self.last_feature_target.remove(&key);
                                false
                            }
                            None => false,
                        }
                    } else {
                        false
                    };
                    if let Some(m) = self.monitors.iter_mut().find(|m| m.id == id) {
                        m.features.insert(code, (value, max));
                        let entry = self
                            .confirmed_monitor_values
                            .entry(id.clone())
                            .or_insert_with(|| ConfirmedMonitorValues::from_monitor(m));
                        match code {
                            0x12 => entry.contrast = value.min(100) as u8,
                            0x62 => {
                                if let Some(p) = pct {
                                    entry.volume = p;
                                }
                                entry.volume_max = max;
                            }
                            0x8D => entry.muted = value == 1,
                            0x60 => entry.current_input = Some(value as u16),
                            0xD6 => entry.power_on = value == 1,
                            _ => {}
                        }
                        if !suppress {
                            match code {
                                0x12 => m.contrast = value.min(100) as u8,
                                0x62 => {
                                    if let Some(p) = pct {
                                        m.volume = p;
                                    }
                                    m.volume_max = max;
                                }
                                0x8D => m.muted = value == 1,
                                0x60 => m.current_input = Some(value as u16),
                                0xD6 => m.power_on = value == 1,
                                _ => {}
                            }
                            need_panel_repaint = true;
                        }
                    }
                }
                IpcMessage::Error {
                    code,
                    message,
                    monitor_id,
                } => {
                    default_logger().error(
                        "tt-app",
                        &format!("ipc error [{code}] (monitor={monitor_id:?}): {message}"),
                    );
                    if let Some(err_id) = monitor_id.as_deref() {
                        if self.rollback_monitor_optimistic_state(err_id) {
                            need_tooltip = true;
                        }
                        if !matches!(
                            code.as_str(),
                            "worker_disconnected"
                                | "worker_exited"
                                | "worker_spawn_failed"
                                | "ddc_quarantined"
                                | "ddc_disabled"
                        ) && let Some(ipc) = self.ipc.as_ref()
                        {
                            ipc.refresh();
                        }
                    }
                    self.panel_banner = Some(self.build_ipc_error_banner(&code, &message));
                    need_panel_repaint = true;
                    need_resize = true;
                }
                IpcMessage::WorkerWarning { message } => {
                    default_logger().warn("tt-app", &format!("worker warning: {message}"));
                    self.panel_banner = Some(self.build_worker_warning_banner(&message));
                    need_panel_repaint = true;
                    need_resize = true;
                }
            }
        }

        if need_tooltip {
            self.update_tray_tooltip();
        }

        let mut actions = Vec::new();
        if got_monitors {
            let cli_overrides_brightness = self
                .pending_cli
                .as_ref()
                .is_some_and(|cli| cli.brightness.is_some() || cli.use_time);
            if !self.startup_schedule_checked {
                self.startup_schedule_checked = true;
                let sched_acts = self.run_startup_schedule_check();
                let schedule_applied = !sched_acts.is_empty();
                actions.extend(sched_acts);
                if self.settings.apply_brightness_at_startup
                    && !schedule_applied
                    && !cli_overrides_brightness
                {
                    actions.extend(self.apply_known_displays_restore(false));
                }
            }
            let mut wake_schedule_applied = false;
            if let Some(since) = self.pending_wake_catchup.take()
                && since.elapsed() <= WAKE_CATCHUP_TIMEOUT
            {
                let wake_acts = self.run_wake_catchup_check();
                wake_schedule_applied = !wake_acts.is_empty();
                actions.extend(wake_acts);
            }
            if !wake_schedule_applied && self.pending_auto_apply.is_some() {
                actions.extend(self.apply_known_displays_restore(true));
            }
            if let Some(cli) = self.pending_cli.take()
                && let Ok(cli_acts) = self.apply_cli_command(&cli)
            {
                actions.extend(cli_acts);
            }
        }
        if need_resize {
            actions.push(DeferredAction::ResizePanelIfVisible);
        } else if need_panel_repaint {
            actions.push(DeferredAction::RenderPanel);
        }
        actions
    }

    fn refresh_tray_icon_rect(&self) {
        TRAY_ICON_RECT_CACHE.set_rect(self.tray.as_ref().and_then(TrayIcon::get_rect));
    }

    fn apply_cli_command(&mut self, cli: &CliArgs) -> Result<Vec<DeferredAction>, String> {
        if cli.is_action_command() || cli.has_monitor_target() {
            cli.validate_command()?;
        }

        let mut actions = Vec::new();
        if cli.use_time {
            actions.extend(self.run_forced_time_check());
        }
        if cli.settings {
            actions.push(DeferredAction::ShowSettings);
        }
        if cli.panel || cli.show_on_start {
            actions.push(DeferredAction::ShowPanel { activate: true });
        }
        if cli.turn_off_displays {
            self.sleep_all_displays();
        }

        let targets: Vec<usize> = if cli.all {
            (0..self.monitors.len()).collect()
        } else if let Some(num) = cli.monitor_num {
            let idx = num as usize;
            if idx >= 1 && idx <= self.monitors.len() {
                vec![idx - 1]
            } else {
                Vec::new()
            }
        } else if let Some(substr) = cli.monitor_id.as_deref() {
            let needle = substr.to_ascii_lowercase();
            self.monitors
                .iter()
                .enumerate()
                .filter(|(_, m)| {
                    m.id.to_ascii_lowercase().contains(&needle)
                        || m.name.to_ascii_lowercase().contains(&needle)
                })
                .map(|(i, _)| i)
                .collect()
        } else {
            Vec::new()
        };

        if cli.has_monitor_action() && targets.is_empty() {
            return Err("No matching monitor found.".to_string());
        }

        if let Some(vcp) = cli.vcp
            && !is_vcp_code_allowed(vcp.code, self.settings.allow_arbitrary_vcp)
        {
            return Err(format!("vcp code 0x{:02X} is not allowed", vcp.code));
        }

        let mut panel_dirty = false;
        let mut tooltip_dirty = false;

        if let Some(op) = cli.brightness {
            let mut changed = false;
            let mut cancelled_ids = Vec::with_capacity(targets.len());
            for &idx in &targets {
                let Some((id, current_b)) =
                    self.monitors.get(idx).map(|m| (m.id.clone(), m.brightness))
                else {
                    continue;
                };
                let next = match op {
                    BrightnessOp::Set(v) => v.clamp(0, 100) as u8,
                    BrightnessOp::Offset(d) => (current_b as i32 + d).clamp(0, 100) as u8,
                };
                if self.dispatch_brightness_route(idx, next, true) {
                    self.record_manual_brightness_override(&id);
                    cancelled_ids.push(id);
                    changed = true;
                }
            }
            if self.cancel_transitions_for(&cancelled_ids) {
                actions.push(DeferredAction::SyncTransitionTimer);
            }
            if changed {
                tooltip_dirty = true;
                panel_dirty = true;
            }
        }

        if let Some(contrast) = cli.contrast {
            let clamped = contrast.min(100);
            for &idx in &targets {
                if let Some(m) = self.monitors.get_mut(idx) {
                    if m.disabled {
                        continue;
                    }
                    m.contrast = clamped;
                    if let Some(ipc) = self.ipc.as_ref() {
                        ipc.set_contrast(m.id.clone(), clamped);
                    }
                    panel_dirty = true;
                }
            }
        }

        if let Some(volume) = cli.volume {
            let clamped = volume.min(100);
            for &idx in &targets {
                if let Some(m) = self.monitors.get_mut(idx) {
                    if m.disabled {
                        continue;
                    }
                    m.volume = clamped;
                    if let Some(ipc) = self.ipc.as_ref() {
                        ipc.set_volume(m.id.clone(), clamped);
                    }
                    panel_dirty = true;
                }
            }
        }

        if let Some(input_code) = cli.input {
            for &idx in &targets {
                if let Some(m) = self.monitors.get_mut(idx) {
                    if m.disabled {
                        continue;
                    }
                    m.current_input = Some(input_code);
                    if let Some(ipc) = self.ipc.as_ref() {
                        ipc.set_input(m.id.clone(), input_code);
                    }
                    panel_dirty = true;
                }
            }
        }

        if let Some(vcp) = cli.vcp {
            for &idx in &targets {
                if let Some(m) = self.monitors.get_mut(idx) {
                    if m.disabled {
                        continue;
                    }
                    if let Some(ipc) = self.ipc.as_ref() {
                        ipc.set_vcp_feature(m.id.clone(), vcp.code, vcp.value);
                    }
                    if let Some(feat) = m.features.get_mut(&vcp.code) {
                        feat.0 = vcp.value as u32;
                    }
                    match vcp.code {
                        0x10 => {
                            m.brightness = vcp.value.min(100) as u8;
                            m.brightness_raw = vcp.value as u32;
                            tooltip_dirty = true;
                        }
                        0x12 => {
                            m.contrast = vcp.value.min(100) as u8;
                        }
                        0x62 => {
                            m.volume = vcp.value.min(100) as u8;
                        }
                        0x60 => {
                            m.current_input = Some(vcp.value);
                        }
                        0xD6 => {
                            m.power_on = vcp.value == 1;
                        }
                        _ => {}
                    }
                    panel_dirty = true;
                }
            }
        }

        if tooltip_dirty {
            self.update_tray_tooltip();
        }
        if panel_dirty {
            actions.push(DeferredAction::RenderPanel);
        }
        if cli.overlay {
            actions.push(DeferredAction::ShowOverlay);
        }

        Ok(actions)
    }

    fn take_ipc_send_slot(&mut self, force_send: bool) -> bool {
        if force_send || self.last_ipc_send.elapsed() >= Duration::from_millis(55) {
            self.last_ipc_send = Instant::now();
            true
        } else {
            false
        }
    }

    fn apply_brightness_change(&mut self, monitor_id: &str, new_val: u8, force_send: bool) {
        let clamped = new_val.min(100);
        let Some(index) = self.monitor_index_by_id(monitor_id) else {
            return;
        };
        let Some(current) = self.monitors.get(index) else {
            return;
        };
        if resolve_brightness_route(current, &self.settings, clamped) == BrightnessRoute::Blocked {
            return;
        }
        let delta = clamped as i32 - effective_level(current, &self.settings) as i32;
        if delta == 0 && !force_send {
            return;
        }

        let updates = if self.settings.linked_levels {
            apply_linked_delta_with_anchor(
                &self.monitors,
                &self.settings,
                delta,
                true,
                Some(&current.id),
            )
        } else {
            vec![(current.id.clone(), clamped)]
        };

        let should_send = self.take_ipc_send_slot(force_send);
        let mut cancelled_ids: Vec<String> = Vec::with_capacity(updates.len());
        for (id, val) in &updates {
            if let Some(idx) = self.monitors.iter().position(|m| &m.id == id)
                && self.dispatch_brightness_route(idx, *val, should_send)
            {
                self.record_manual_brightness_override(id);
                cancelled_ids.push(id.clone());
            }
        }
        if self.cancel_transitions_for(&cancelled_ids) && self.active_transitions.is_empty() {
            self.stop_transition_timer_now();
        }

        if should_send {
            self.request_tray_update(force_send);
        }
        self.request_panel_repaint();
    }

    fn apply_vcp_feature_slider(
        &mut self,
        monitor_id: &str,
        vcp_code: u8,
        new_val: u8,
        force_send: bool,
    ) {
        let clamped = new_val.min(100);
        let Some(index) = self.monitor_index_by_id(monitor_id) else {
            return;
        };
        let already_same = match self.monitors.get(index) {
            Some(m) => {
                let current = match vcp_code {
                    0x12 => m.contrast,
                    0x62 => m.volume,
                    _ => return,
                };
                m.disabled || (current == clamped && !force_send)
            }
            None => return,
        };
        if already_same {
            return;
        }
        self.ensure_confirmed_snapshot(index);
        let Some(m) = self.monitors.get_mut(index) else {
            return;
        };
        match vcp_code {
            0x12 => m.contrast = clamped,
            0x62 => m.volume = clamped,
            _ => return,
        }
        let id = m.id.clone();
        self.last_feature_target
            .insert((id.clone(), vcp_code), (Instant::now(), clamped));

        if self.take_ipc_send_slot(force_send)
            && let Some(ipc) = self.ipc.as_ref()
        {
            match vcp_code {
                0x12 => ipc.set_contrast(id, clamped),
                0x62 => ipc.set_volume(id, clamped),
                _ => {}
            }
        }
        self.request_panel_repaint();
    }

    fn apply_sdr_change(&mut self, monitor_id: &str, new_val: u8, force_send: bool) {
        let clamped = new_val.min(100);
        let Some(index) = self.monitor_index_by_id(monitor_id) else {
            return;
        };
        let should_apply = self.monitors.get(index).is_some_and(|m| {
            should_apply_sdr_change(m.is_hdr, m.sdr_white_level_nits, clamped, force_send)
        });
        if !should_apply {
            return;
        }
        self.ensure_confirmed_snapshot(index);
        let Some(m) = self.monitors.get_mut(index) else {
            return;
        };
        let nits = tt_core::percent_to_sdr_nits(clamped);
        m.sdr_white_level_nits = Some(nits);
        let id = m.id.clone();

        if self.take_ipc_send_slot(force_send)
            && let Some(ipc) = self.ipc.as_ref()
        {
            self.last_brightness_target.insert(
                (id.clone(), BrightnessChannel::Sdr),
                (Instant::now(), clamped),
            );
            ipc.set_sdr_white_level(id, clamped);
        }
        self.request_panel_repaint();
    }

    fn apply_slider_change(
        &mut self,
        monitor_id: &str,
        kind: SliderKind,
        val: u8,
        force_send: bool,
    ) {
        match kind {
            SliderKind::Brightness => self.apply_brightness_change(monitor_id, val, force_send),
            SliderKind::Contrast => {
                self.apply_vcp_feature_slider(monitor_id, 0x12, val, force_send)
            }
            SliderKind::Volume => self.apply_vcp_feature_slider(monitor_id, 0x62, val, force_send),
            SliderKind::Sdr => self.apply_sdr_change(monitor_id, val, force_send),
        }
    }

    fn current_slider_value(&self, monitor_id: &str, kind: SliderKind) -> Option<u8> {
        let idx = self.monitor_index_by_id(monitor_id)?;
        let m = self.monitors.get(idx)?;
        Some(match kind {
            SliderKind::Brightness => effective_level(m, &self.settings),
            SliderKind::Contrast => m.contrast,
            SliderKind::Volume => m.volume,
            SliderKind::Sdr => m
                .sdr_white_level_nits
                .map(tt_core::sdr_nits_to_percent)
                .unwrap_or(50),
        })
    }

    fn step_slider_by(&mut self, monitor_id: &str, kind: SliderKind, delta: i32) {
        if let Some(cur) = self.current_slider_value(monitor_id, kind) {
            let next = (cur as i32 + delta).clamp(0, 100) as u8;
            self.apply_slider_change(monitor_id, kind, next, true);
        }
    }

    fn clamp_panel_focus_state(&mut self) {
        if self.panel_focus == PanelHit::None {
            return;
        }
        let current = self.panel_focus.clone();
        let next = {
            let (layout, _) = self.panel_layout_cached();
            clamp_panel_focus(&current, layout)
        };
        if next != self.panel_focus {
            self.panel_focus = next;
            self.panel_tooltip_dismissed_for = None;
        }
    }

    fn clamp_settings_focus_state(&mut self) {
        if self.settings_focus == SettingsHit::None {
            return;
        }
        let current = self.settings_focus;
        let _ = self.settings_layout_cached();
        let Some(layout) = self.settings_layout_cache.cached() else {
            return;
        };
        let next = clamp_settings_focus(current, layout, &self.settings);
        self.settings_focus = next;
    }

    fn sync_panel_a11y(&mut self) -> Option<A11yQueuedEvents> {
        self.a11y_dirty.take_dirty(A11yWindowKind::Panel);
        if !should_sync_a11y(unsafe { IsWindowVisible(self.panel_hwnd).as_bool() })
            || self.a11y_panel.is_none()
        {
            return None;
        }
        let _ = self.panel_layout_cached();
        let (_, layout) = self.panel_layout_cache.cached()?;
        let panel_hwnd = self.panel_hwnd;
        let monitors = &self.monitors;
        let settings = &self.settings;
        let panel_banner = self.panel_banner.as_ref();
        let worker_status = self.worker_status;
        let focused = &self.panel_focus;
        let strings = &self.panel_strings;
        let language_tag = self.catalog.code();
        let a11y_panel_map = &mut self.a11y_panel_map;
        self.a11y_panel.as_mut().and_then(|adapter| {
            adapter.update_if_active(|| {
                let dpi = window_dpi(panel_hwnd);
                let ctx = PanelA11yContext {
                    banner: panel_banner,
                    language_tag,
                };
                let (update, map) = build_panel_tree_update(
                    layout,
                    monitors,
                    settings,
                    worker_status,
                    focused,
                    strings,
                    &ctx,
                    dpi,
                );
                *a11y_panel_map = map;
                update
            })
        })
    }

    fn sync_settings_a11y(&mut self) -> Option<A11yQueuedEvents> {
        self.a11y_dirty.take_dirty(A11yWindowKind::Settings);
        if !should_sync_a11y(unsafe { IsWindowVisible(self.settings_hwnd).as_bool() })
            || self.a11y_settings.is_none()
        {
            return None;
        }
        let _ = self.settings_layout_cached();
        let layout = self.settings_layout_cache.cached()?;
        let settings_hwnd = self.settings_hwnd;
        let active_tab = self.settings_tab;
        let settings = &self.settings;
        let monitors = &self.monitors;
        let capturing = match self.hotkey_capture.as_ref() {
            Some(HotkeyCaptureState::Existing { index, .. }) => Some(*index),
            Some(HotkeyCaptureState::NewDraft(_)) => Some(settings.hotkeys.len()),
            None => None,
        };
        let hotkey_statuses = &self.hotkey_statuses;
        let reset_confirm_pending = self.reset_confirm_pending;
        let active_warning = self
            .settings_save_warning
            .as_deref()
            .or(self.settings_load_warning.as_deref())
            .or(self.autolaunch_warning.as_deref());
        let report_status = self.report_status.as_deref();
        let update_status = &self.update_status;
        let catalog = &self.catalog;
        let language_dropdown_open = self.language_dropdown_open;
        let expanded_time_rules = &self.expanded_time_rules;
        let current_lux = self.current_lux;
        let current_sensor_error = self.current_sensor_error.as_ref();
        let focused = self.settings_focus;
        let strings = &self.panel_strings;
        let a11y_settings_map = &mut self.a11y_settings_map;
        self.a11y_settings.as_mut().and_then(|adapter| {
            adapter.update_if_active(|| {
                let dpi = window_dpi(settings_hwnd);
                let sensor_status = (active_tab == SettingsTab::LightSensor)
                    .then_some((current_lux, current_sensor_error));
                let live_status = settings_live_status_text_for(
                    active_warning,
                    report_status,
                    update_status,
                    sensor_status,
                    catalog,
                    strings,
                );
                let (u_btn, u_enabled) = update_button_state_for(update_status, catalog, strings);
                let ctx = SettingsA11yContext {
                    live_status_text: &live_status,
                    update_button_label: &u_btn,
                    update_action_enabled: u_enabled,
                    capturing_hotkey: capturing,
                    hotkey_statuses,
                    reset_confirm_pending,
                    language_dropdown_open,
                    expanded_time_rules: Some(expanded_time_rules),
                    current_lux,
                    current_sensor_error,
                    language_tag: catalog.code(),
                };
                let (mut update, map) = build_settings_tree_update(
                    layout, settings, monitors, focused, &ctx, strings, dpi,
                );
                settings_tab_selected_fixup(&mut update, active_tab);
                *a11y_settings_map = map;
                update
            })
        })
    }

    fn sync_overlay_a11y(&mut self) -> Option<A11yQueuedEvents> {
        self.a11y_dirty.take_dirty(A11yWindowKind::Overlay);
        if !should_sync_a11y(unsafe { IsWindowVisible(self.overlay_hwnd).as_bool() }) {
            return None;
        }
        let overlay_hwnd = self.overlay_hwnd;
        let monitors = &self.monitors;
        let settings = &self.settings;
        let lid_closed = self.lid_closed;
        let text_scale = self.text_scale;
        let strings = &self.panel_strings;
        let language_tag = self.catalog.code();
        self.a11y_overlay.as_mut().and_then(|adapter| {
            adapter.update_if_active(|| {
                let visible: Vec<MonitorInfo> =
                    filter_visible_monitor_indices(monitors, settings, lid_closed)
                        .into_iter()
                        .filter_map(|i| monitors.get(i).cloned())
                        .collect();
                let dpi = window_dpi(overlay_hwnd);
                let classic = settings.overlay_style == OverlayStyle::Classic;
                let (width, height) = overlay_dimensions(visible.len(), classic, text_scale);
                let ctx = OverlayA11yContext {
                    strings,
                    language_tag,
                };
                build_overlay_tree_update(&visible, settings, &ctx, width, height, dpi)
            })
        })
    }

    fn activate_panel_hit(&mut self, hit: &PanelHit) -> Vec<DeferredAction> {
        let mut acts = Vec::new();
        match hit {
            PanelHit::BannerRetry => {
                self.refresh_or_reconnect(true);
            }
            PanelHit::BannerReenableDdc => {
                let q_ids = self
                    .panel_banner
                    .as_ref()
                    .map(|b| b.quarantined_monitor_ids.clone())
                    .unwrap_or_default();
                if !q_ids.is_empty() {
                    if let Some(ipc) = self.ipc.as_ref() {
                        let _ = ipc.restart_if_disconnected();
                        for id in q_ids {
                            ipc.clear_quarantine(id);
                        }
                    }
                    self.refresh_or_reconnect(true);
                }
                self.panel_banner = None;
                self.clamp_panel_focus_state();
                acts.push(DeferredAction::ResizePanelIfVisible);
            }
            PanelHit::BannerDismiss => {
                self.panel_banner = None;
                self.clamp_panel_focus_state();
                acts.push(DeferredAction::ResizePanelIfVisible);
            }
            PanelHit::MuteToggle(monitor_id) => {
                let toggle = self.monitor_index_by_id(monitor_id).and_then(|idx| {
                    self.ensure_confirmed_snapshot(idx);
                    self.monitors.get_mut(idx).map(|m| {
                        m.muted = !m.muted;
                        (m.id.clone(), m.muted)
                    })
                });
                if let Some((id, muted)) = toggle {
                    if let Some(ipc) = self.ipc.as_ref() {
                        ipc.set_mute(id, muted);
                    }
                    acts.push(DeferredAction::RenderPanel);
                }
            }
            PanelHit::InputButton(monitor_id, code) => {
                let change = self.monitor_index_by_id(monitor_id).and_then(|idx| {
                    self.ensure_confirmed_snapshot(idx);
                    self.monitors.get_mut(idx).map(|m| {
                        m.current_input = Some(*code);
                        m.id.clone()
                    })
                });
                if let Some(id) = change {
                    if let Some(ipc) = self.ipc.as_ref() {
                        ipc.set_input(id, *code);
                    }
                    acts.push(DeferredAction::RenderPanel);
                }
            }
            PanelHit::PowerButton(monitor_id) => {
                let toggle = self.monitor_index_by_id(monitor_id).and_then(|idx| {
                    self.ensure_confirmed_snapshot(idx);
                    self.monitors.get_mut(idx).map(|m| {
                        m.power_on = !m.power_on;
                        (m.id.clone(), m.power_on)
                    })
                });
                if let Some((id, on)) = toggle {
                    if let Some(ipc) = self.ipc.as_ref() {
                        ipc.set_power(id, on);
                    }
                    acts.push(DeferredAction::RenderPanel);
                }
            }
            PanelHit::FeaturesToggle(monitor_id) => {
                let mut need_caps = false;
                if let Some((id, missing)) = self
                    .monitor_index_by_id(monitor_id)
                    .and_then(|idx| self.monitors.get(idx))
                    .map(|m| (m.id.clone(), !m.supports_input && !m.supports_volume))
                {
                    if !self.expanded_features.remove(&id) {
                        self.expanded_features.insert(id);
                        need_caps = missing;
                    }
                    self.clamp_panel_focus_state();
                    acts.push(DeferredAction::ResizePanelIfVisible);
                }
                if need_caps && let Some(ipc) = self.ipc.as_ref() {
                    ipc.probe_capabilities();
                }
            }
            PanelHit::FooterPowerButton => {
                self.sleep_all_displays();
            }
            PanelHit::LinkButton => {
                self.settings.linked_levels = !self.settings.linked_levels;
                self.save_settings();
                acts.push(DeferredAction::RenderPanel);
            }
            PanelHit::RefreshButton | PanelHit::RetryButton => {
                self.refresh_or_reconnect(true);
            }
            PanelHit::TroubleshootingLink => {
                open_external_url(TROUBLESHOOTING_GUIDE_URL);
            }
            PanelHit::EmptyOpenSettings => {
                self.settings_tab = SettingsTab::Monitors;
                self.settings_scroll_y = 0.0;
                acts.push(DeferredAction::HidePanel);
                acts.push(DeferredAction::ShowSettings);
            }
            PanelHit::SettingsButton => {
                acts.push(DeferredAction::HidePanel);
                acts.push(DeferredAction::ShowSettings);
            }
            PanelHit::BrightnessSlider(_)
            | PanelHit::ContrastSlider(_)
            | PanelHit::VolumeSlider(_)
            | PanelHit::SdrSlider(_)
            | PanelHit::None => {}
        }
        acts
    }

    fn drain_a11y_actions(&mut self) -> Vec<DeferredAction> {
        let Some(queue) = self.a11y_action_queue.as_ref() else {
            return Vec::new();
        };
        let events = queue.drain();
        let mut acts = Vec::new();
        for ev in events {
            match ev.window {
                A11yWindowKind::Panel => {
                    let Some(hit) = self.a11y_panel_map.get(&ev.request.target).cloned() else {
                        continue;
                    };
                    match ev.request.action {
                        Action::Focus => {
                            self.panel_focus = hit;
                            self.keyboard_focus_visible = true;
                            self.panel_tooltip_dismissed_for = None;
                            self.scroll_panel_focus_into_view();
                            acts.push(DeferredAction::RenderPanel);
                        }
                        Action::Click => {
                            self.panel_focus = hit.clone();
                            acts.extend(self.activate_panel_hit(&hit));
                        }
                        Action::SetValue => {
                            if let (Some((id, kind)), Some(ActionData::NumericValue(v))) =
                                (hit.slider_info(), ev.request.data)
                            {
                                let id = id.to_string();
                                let clamped = v.round().clamp(0.0, 100.0) as u8;
                                self.apply_slider_change(&id, kind, clamped, true);
                                acts.push(DeferredAction::RenderPanel);
                            }
                        }
                        Action::Increment => {
                            if let Some((id, kind)) = hit.slider_info() {
                                let id = id.to_string();
                                let step = self.settings.scroll_amount.max(1) as i32;
                                self.step_slider_by(&id, kind, step);
                                acts.push(DeferredAction::RenderPanel);
                            }
                        }
                        Action::Decrement => {
                            if let Some((id, kind)) = hit.slider_info() {
                                let id = id.to_string();
                                let step = self.settings.scroll_amount.max(1) as i32;
                                self.step_slider_by(&id, kind, -step);
                                acts.push(DeferredAction::RenderPanel);
                            }
                        }
                        _ => {}
                    }
                }
                A11yWindowKind::Settings => {
                    let Some(&hit) = self.a11y_settings_map.get(&ev.request.target) else {
                        continue;
                    };
                    match ev.request.action {
                        Action::Focus => {
                            self.settings_focus = hit;
                            self.keyboard_focus_visible = true;
                            self.scroll_settings_focus_into_view();
                            acts.push(DeferredAction::RenderSettings);
                        }
                        Action::Click => {
                            self.settings_focus = hit;
                            acts.extend(activate_settings_hit(self, hit));
                        }
                        Action::Increment => {
                            if let Some(plus_hit) = stepper_plus_for_minus(hit) {
                                self.settings_focus = hit;
                                acts.extend(activate_settings_hit(self, plus_hit));
                            }
                        }
                        Action::Decrement => {
                            if stepper_plus_for_minus(hit).is_some() {
                                self.settings_focus = hit;
                                acts.extend(activate_settings_hit(self, hit));
                            }
                        }
                        Action::SetValue => {
                            if let Some(ActionData::NumericValue(v)) = ev.request.data {
                                self.settings_focus = hit;
                                acts.extend(apply_settings_spinbutton_value(self, hit, v));
                            }
                        }
                        _ => {}
                    }
                }
                A11yWindowKind::Intro => {
                    let Some(&hit) = self.a11y_intro_map.get(&ev.request.target) else {
                        continue;
                    };
                    match ev.request.action {
                        Action::Focus => {
                            self.intro_focus = hit;
                            self.keyboard_focus_visible = true;
                            acts.push(DeferredAction::RenderIntro);
                        }
                        Action::Click => {
                            self.intro_focus = hit;
                            acts.extend(self.activate_intro_hit(hit));
                        }
                        _ => {}
                    }
                }
                A11yWindowKind::Overlay => {}
            }
        }
        acts
    }

    fn intro_client_dip(&self) -> (f32, f32) {
        let mut rc = RECT::default();
        let dpi = window_dpi(self.intro_hwnd);
        let scale = (dpi / 96.0).max(1.0);
        unsafe {
            let _ = GetClientRect(self.intro_hwnd, &mut rc);
        }
        let w = (rc.right - rc.left) as f32 / scale;
        let h = (rc.bottom - rc.top) as f32 / scale;
        let (def_w, def_h) = intro_dimensions(self.text_scale);
        (
            if w > 100.0 { w } else { def_w },
            if h > 100.0 { h } else { def_h },
        )
    }

    fn intro_layout(&self) -> IntroLayout {
        let (w, h) = self.intro_client_dip();
        IntroLayout::compute(w, h, self.text_scale, self.is_rtl)
    }

    fn compute_intro_rect(&self) -> (HWND, i32, i32, i32, i32) {
        let (w_dip, h_dip) = intro_dimensions(self.text_scale);
        let dpi = window_dpi(self.intro_hwnd);
        let scale = (dpi / 96.0).max(1.0);
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let mut wr = RECT {
            left: 0,
            top: 0,
            right: (w_dip * scale).round() as i32,
            bottom: (h_dip * scale).round() as i32,
        };
        unsafe {
            let _ = AdjustWindowRectExForDpi(&mut wr, style, false, Default::default(), dpi as u32);
        }
        let win_w = wr.right - wr.left;
        let win_h = wr.bottom - wr.top;

        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = unsafe {
            let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                mi.rcWork
            } else {
                RECT {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1080,
                }
            }
        };
        let x = work.left + ((work.right - work.left - win_w) / 2).max(0);
        let y = work.top + ((work.bottom - work.top - win_h) / 2).max(0);
        (self.intro_hwnd, x, y, win_w, win_h)
    }

    fn render_intro(&mut self) {
        self.paint_intro();
        self.schedule_a11y_sync(A11yWindowKind::Intro);
    }

    fn paint_intro(&mut self) {
        if !unsafe { IsWindowVisible(self.intro_hwnd).as_bool() } {
            return;
        }
        self.ensure_render_resources();
        let dpi = window_dpi(self.intro_hwnd);
        let backdrop_transparent = self.effective_backdrop() != BackdropMode::Solid;
        let hw = self.settings.hardware_rendering;
        let layout = self.intro_layout();
        let Some(res) = self.res.as_ref() else {
            return;
        };
        let render_state = IntroRenderState {
            strings: &self.panel_strings,
            hovered: self.intro_hover,
            pressed: self
                .intro_pressed
                .active_hit()
                .copied()
                .unwrap_or(IntroHit::None),
            focused: self.intro_focus,
            show_focus_ring: self.keyboard_focus_visible,
            backdrop_transparent,
        };
        unsafe {
            draw_d2d_frame(
                &mut self.intro_rt,
                res,
                self.intro_hwnd,
                dpi,
                hw,
                |base, brushes| {
                    draw_intro(base, res, brushes, &self.palette, &render_state, &layout);
                },
            );
        }
    }

    fn sync_intro_a11y(&mut self) -> Option<A11yQueuedEvents> {
        self.a11y_dirty.take_dirty(A11yWindowKind::Intro);
        if !should_sync_a11y(unsafe { IsWindowVisible(self.intro_hwnd).as_bool() }) {
            return None;
        }
        let intro_hwnd = self.intro_hwnd;
        let text_scale = self.text_scale;
        let is_rtl = self.is_rtl;
        let strings = &self.panel_strings;
        let language_tag = self.catalog.code();
        let focused = self.intro_focus;
        let a11y_intro_map = &mut self.a11y_intro_map;
        self.a11y_intro.as_mut().and_then(|adapter| {
            adapter.update_if_active(|| {
                let dpi = window_dpi(intro_hwnd);
                let (w, h) = intro_client_dip_for_hwnd(intro_hwnd, text_scale);
                let layout = IntroLayout::compute(w, h, text_scale, is_rtl);
                let (update, map) =
                    build_intro_tree_update(&layout, strings, focused, language_tag, dpi);
                *a11y_intro_map = map;
                update
            })
        })
    }

    fn dismiss_intro(&mut self) -> Vec<DeferredAction> {
        if !self.settings.intro_shown {
            self.settings.intro_shown = true;
            self.save_settings();
        }
        vec![DeferredAction::HideIntro]
    }

    fn activate_intro_hit(&mut self, hit: IntroHit) -> Vec<DeferredAction> {
        match hit {
            IntroHit::OpenPanel => {
                let mut acts = self.dismiss_intro();
                acts.push(DeferredAction::ShowPanel { activate: true });
                acts
            }
            IntroHit::Dismiss => self.dismiss_intro(),
            IntroHit::None => Vec::new(),
        }
    }

    fn scroll_panel_focus_into_view(&mut self) {
        if self.panel_focus == PanelHit::None || self.panel_focus.is_footer_button() {
            return;
        }
        let focused = self.panel_focus.clone();
        let (viewport, max_scroll, target_rect) = {
            let (layout, _) = self.panel_layout_cached();
            let target_rect = layout
                .focus_order()
                .into_iter()
                .find(|(h, _)| *h == focused)
                .map(|(_, r)| r);
            (layout.viewport, layout.max_scroll, target_rect)
        };
        if let Some(r) = target_rect {
            self.panel_scroll_y =
                compute_scroll_for_rect(r, viewport, self.panel_scroll_y, max_scroll);
        }
    }

    fn scroll_settings_focus_into_view(&mut self) {
        let is_tab = matches!(self.settings_focus, SettingsHit::Tab(_));
        if !is_tab && !is_scrollable_settings_hit(self.settings_tab, self.settings_focus) {
            return;
        }
        let _ = self.settings_layout_cached();
        let Some(layout) = self.settings_layout_cache.cached() else {
            return;
        };
        let target_rect = layout
            .focus_order(&self.settings)
            .into_iter()
            .find(|(h, _)| *h == self.settings_focus)
            .map(|(_, r)| r);
        let (viewport, max_scroll, sidebar_viewport, sidebar_max_scroll) = (
            layout.viewport,
            layout.max_scroll,
            layout.sidebar_viewport,
            layout.sidebar_max_scroll,
        );
        if let Some(r) = target_rect {
            if is_tab {
                self.settings_sidebar_scroll_y = compute_scroll_for_rect(
                    r,
                    sidebar_viewport,
                    self.settings_sidebar_scroll_y,
                    sidebar_max_scroll,
                );
            } else {
                self.settings_scroll_y =
                    compute_scroll_for_rect(r, viewport, self.settings_scroll_y, max_scroll);
            }
        }
    }

    fn sleep_all_displays(&mut self) {
        if self.settings.sleep_action == "ddc" {
            if let Some(ipc) = self.ipc.as_ref() {
                for m in &mut self.monitors {
                    if m.supports_power {
                        m.power_on = false;
                        ipc.set_power(m.id.clone(), false);
                    }
                }
            }
            self.render_panel();
        } else if !self.panel_hwnd.0.is_null() {
            unsafe {
                let _ = SetTimer(
                    self.panel_hwnd,
                    TIMER_SLEEP_DISPLAYS,
                    SLEEP_DISPLAYS_DELAY_MS,
                    None,
                );
            }
        }
    }

    fn drain_pipe_requests(&mut self, reqs: Vec<PipeRequest>) -> Vec<DeferredAction> {
        let mut actions = Vec::new();
        for req in reqs {
            if req.args.list {
                let json = serde_json::to_string(&self.monitors).unwrap_or_else(|_| "[]".into());
                let _ = req.reply.try_send(json);
                continue;
            }
            match self.apply_cli_command(&req.args) {
                Ok(cli_acts) => {
                    actions.extend(cli_acts);
                    let _ = req.reply.try_send("ok".into());
                }
                Err(err) => {
                    let err_json = serde_json::json!({ "error": err }).to_string();
                    let _ = req.reply.try_send(err_json);
                }
            }
        }
        actions
    }

    fn drain_pipe(&mut self) -> Vec<DeferredAction> {
        let mut reqs = Vec::new();
        if let Some(rx) = self.pipe_rx.as_ref() {
            while let Ok(req) = rx.try_recv() {
                reqs.push(req);
            }
        }
        self.drain_pipe_requests(reqs)
    }

    fn drain_udp(&mut self) -> Vec<DeferredAction> {
        let mut reqs = Vec::new();
        if let Some(rx) = self.udp_rx.as_ref() {
            while let Ok(req) = rx.try_recv() {
                reqs.push(req);
            }
        }
        self.drain_pipe_requests(reqs)
    }

    fn open_settings_file(&self) {
        let path = default_settings_path();
        let wide_path: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let _ = ShellExecuteW(
                None,
                w!("open"),
                PCWSTR(wide_path.as_ptr()),
                None,
                None,
                SW_SHOWNORMAL,
            );
        }
    }

    fn reset_settings(&mut self) -> Vec<DeferredAction> {
        let keep_mock = self.settings.use_mock_monitors;
        let keep_intro_shown = self.settings.intro_shown;
        let prev_hw = self.settings.hardware_rendering;
        let was_auto_launch = self.settings.auto_launch;
        self.cancel_hotkey_capture();
        self.settings = AppSettings::default();
        self.settings.use_mock_monitors = keep_mock;
        self.settings.intro_shown = keep_intro_shown;
        TASKBAR_SCROLL_MODE.store(self.settings.taskbar_scroll_mode.as_u8(), Ordering::Relaxed);
        if prev_hw != self.settings.hardware_rendering {
            self.drop_all_render_targets();
        }
        self.reload_localization();
        self.settings_scroll_y = 0.0;
        self.sync_scheduler_config();
        self.scheduler.clear_last_event();
        self.pending_wake_catchup = None;
        self.reset_light_sensor_runtime_state();
        self.manual_sensor_overrides.clear();
        let cancelled = self.cancel_all_transitions();
        self.save_settings();
        if was_auto_launch {
            self.spawn_autolaunch_update(false);
        }
        self.sync_worker_config();
        self.refresh_or_reconnect(true);
        let mut acts = self.refresh_palette();
        self.update_tray_tooltip();
        acts.push(DeferredAction::SyncAutomationTimer);
        if cancelled {
            acts.push(DeferredAction::SyncTransitionTimer);
        }
        acts.push(DeferredAction::ReregisterHotkeys);
        acts.push(DeferredAction::ResizePanelIfVisible);
        acts.push(DeferredAction::RenderIntro);
        acts
    }

    fn apply_immediate_brightness_updates(
        &mut self,
        targets: impl IntoIterator<Item = (usize, u8)>,
    ) -> Vec<DeferredAction> {
        let mut changed = false;
        let mut cancelled_ids = Vec::new();
        for (idx, val) in targets {
            let Some(id) = self.monitors.get(idx).map(|m| m.id.clone()) else {
                continue;
            };
            if self.dispatch_brightness_route(idx, val, true) {
                self.record_manual_brightness_override(&id);
                cancelled_ids.push(id);
                changed = true;
            }
        }
        let cancelled = self.cancel_transitions_for(&cancelled_ids);
        if !changed {
            return Vec::new();
        }
        self.request_tray_update(false);
        let mut acts = vec![DeferredAction::ShowOverlay, DeferredAction::RenderPanel];
        if cancelled {
            acts.push(DeferredAction::SyncTransitionTimer);
        }
        acts
    }

    fn handle_delta_with_step(&mut self, step: i32) -> Vec<DeferredAction> {
        let updates = apply_linked_delta_with_settings(
            &self.monitors,
            &self.settings,
            step,
            self.settings.linked_levels,
        );
        if updates.is_empty() {
            return Vec::new();
        }
        let targets: Vec<(usize, u8)> = updates
            .into_iter()
            .filter_map(|(id, val)| {
                self.monitors
                    .iter()
                    .position(|m| m.id == id)
                    .map(|idx| (idx, val))
            })
            .collect();
        self.apply_immediate_brightness_updates(targets)
    }

    fn handle_hotkey_delta(&mut self, sign: i32) -> Vec<DeferredAction> {
        let step = self.settings.hotkey_percent.clamp(1, 50) as i32 * sign;
        self.handle_delta_with_step(step)
    }

    fn find_monitor_index_by_target(&self, target: &str) -> Option<usize> {
        if target == ACTIVE_MONITOR_TARGET {
            return resolve_active_monitor_index(&self.monitors);
        }
        self.monitors
            .iter()
            .position(|m| m.key == target || m.id == target)
    }

    fn target_monitor_indices(&self, target_monitor: Option<&str>) -> Vec<usize> {
        if let Some(target) = target_monitor {
            self.find_monitor_index_by_target(target)
                .into_iter()
                .collect()
        } else {
            (0..self.monitors.len())
                .filter(|&i| !self.monitors[i].disabled)
                .collect()
        }
    }

    fn handle_hotkey_delta_target(
        &mut self,
        sign: i32,
        target_monitor: Option<&str>,
    ) -> Vec<DeferredAction> {
        let Some(target) = target_monitor else {
            return self.handle_hotkey_delta(sign);
        };
        let Some(idx) = self.find_monitor_index_by_target(target) else {
            return Vec::new();
        };
        let step_i32 = self.settings.hotkey_percent.clamp(1, 50) as i32 * sign;
        let current = effective_level(&self.monitors[idx], &self.settings) as f64;
        let next = apply_offset(current, step_i32 as f64);

        if self.settings.linked_levels {
            if self.settings.hotkeys_break_linked_levels {
                let acts = self.apply_immediate_brightness_updates(std::iter::once((idx, next)));
                if !acts.is_empty() {
                    self.settings.linked_levels = false;
                    self.save_settings();
                }
                return acts;
            }
            let anchor_id = self.monitors[idx].id.clone();
            let updates = apply_linked_delta_with_anchor(
                &self.monitors,
                &self.settings,
                step_i32,
                true,
                Some(&anchor_id),
            );
            let targets: Vec<(usize, u8)> = updates
                .into_iter()
                .filter_map(|(id, val)| {
                    self.monitors
                        .iter()
                        .position(|m| m.id == id)
                        .map(|i| (i, val))
                })
                .collect();
            return self.apply_immediate_brightness_updates(targets);
        }

        self.apply_immediate_brightness_updates(std::iter::once((idx, next)))
    }

    fn handle_hotkey_set_brightness(
        &mut self,
        level: u8,
        target_monitor: Option<&str>,
    ) -> Vec<DeferredAction> {
        let target_val = level.min(100);
        if let Some(key) = target_monitor {
            let Some(idx) = self.find_monitor_index_by_target(key) else {
                return Vec::new();
            };
            if self.settings.linked_levels {
                if self.settings.hotkeys_break_linked_levels {
                    let acts =
                        self.apply_immediate_brightness_updates(std::iter::once((idx, target_val)));
                    if !acts.is_empty() {
                        self.settings.linked_levels = false;
                        self.save_settings();
                    }
                    return acts;
                }
                let targets: Vec<(usize, u8)> = self
                    .panel_visible_indices()
                    .into_iter()
                    .map(|i| (i, target_val))
                    .collect();
                if targets.is_empty() {
                    return Vec::new();
                }
                return self.apply_immediate_brightness_updates(targets);
            }
            return self.apply_immediate_brightness_updates(std::iter::once((idx, target_val)));
        }
        let targets: Vec<(usize, u8)> = (0..self.monitors.len())
            .map(|idx| (idx, target_val))
            .collect();
        if targets.is_empty() {
            return Vec::new();
        }
        self.apply_immediate_brightness_updates(targets)
    }

    fn handle_hotkey_cycle_brightness(
        &mut self,
        binding_id: &str,
        presets: &[u8],
        target_monitor: Option<&str>,
    ) -> Vec<DeferredAction> {
        let values: Vec<f64> = if presets.is_empty() {
            vec![25.0, 50.0, 75.0, 100.0]
        } else {
            presets.iter().map(|&v| v.min(100) as f64).collect()
        };
        let current = match target_monitor {
            Some(key) => self
                .find_monitor_index_by_target(key)
                .map(|i| self.monitors[i].brightness)
                .unwrap_or(0),
            None => self
                .monitors
                .iter()
                .find(|m| !m.disabled)
                .map(|m| m.brightness)
                .unwrap_or(0),
        };
        let Some(next) = self.hotkey_cycle_state.next_brightness_with_tolerance(
            binding_id,
            current as i32,
            &values,
            2.0,
        ) else {
            return Vec::new();
        };
        self.handle_hotkey_set_brightness(next, target_monitor)
    }

    fn handle_hotkey_turn_off_displays(
        &mut self,
        target_monitor: Option<&str>,
    ) -> Vec<DeferredAction> {
        if let Some(key) = target_monitor {
            if let Some(idx) = self.find_monitor_index_by_target(key) {
                let id = self.monitors[idx].id.clone();
                self.monitors[idx].power_on = false;
                if let Some(ipc) = self.ipc.as_ref() {
                    ipc.set_power(id, false);
                }
                return vec![DeferredAction::RenderPanel];
            }
            return Vec::new();
        }
        self.sleep_all_displays();
        Vec::new()
    }

    fn handle_hotkey_contrast_delta(
        &mut self,
        sign: i32,
        target_monitor: Option<&str>,
    ) -> Vec<DeferredAction> {
        let step = self.settings.hotkey_percent.clamp(1, 50) as i32 * sign;
        let indices = self.target_monitor_indices(target_monitor);
        let mut changed = false;
        for idx in indices {
            let Some(m) = self.monitors.get_mut(idx) else {
                continue;
            };
            if m.disabled || !m.supports_contrast {
                continue;
            }
            let next = (m.contrast as i32 + step).clamp(0, 100) as u8;
            if next != m.contrast {
                m.contrast = next;
                let id = m.id.clone();
                if let Some(ipc) = self.ipc.as_ref() {
                    ipc.set_contrast(id, next);
                }
                changed = true;
            }
        }
        if changed {
            vec![DeferredAction::RenderPanel]
        } else {
            Vec::new()
        }
    }

    fn handle_hotkey_volume_delta(
        &mut self,
        sign: i32,
        target_monitor: Option<&str>,
    ) -> Vec<DeferredAction> {
        let step = self.settings.hotkey_percent.clamp(1, 50) as i32 * sign;
        let indices = self.target_monitor_indices(target_monitor);
        let mut changed = false;
        for idx in indices {
            let Some(m) = self.monitors.get_mut(idx) else {
                continue;
            };
            if m.disabled || !m.supports_volume {
                continue;
            }
            let next = (m.volume as i32 + step).clamp(0, 100) as u8;
            if next != m.volume {
                m.volume = next;
                let id = m.id.clone();
                if let Some(ipc) = self.ipc.as_ref() {
                    ipc.set_volume(id, next);
                }
                changed = true;
            }
        }
        if changed {
            vec![DeferredAction::RenderPanel]
        } else {
            Vec::new()
        }
    }

    fn handle_hotkey_toggle_mute(&mut self, target_monitor: Option<&str>) -> Vec<DeferredAction> {
        let indices = self.target_monitor_indices(target_monitor);
        let mut changed = false;
        for idx in indices {
            let Some(m) = self.monitors.get_mut(idx) else {
                continue;
            };
            if m.disabled || (!m.supports_mute && !m.supports_volume) {
                continue;
            }
            let next = !m.muted;
            m.muted = next;
            let id = m.id.clone();
            if let Some(ipc) = self.ipc.as_ref() {
                ipc.set_mute(id, next);
            }
            changed = true;
        }
        if changed {
            vec![DeferredAction::RenderPanel]
        } else {
            Vec::new()
        }
    }

    fn handle_hotkey_set_input(
        &mut self,
        input_code: u16,
        target_monitor: Option<&str>,
    ) -> Vec<DeferredAction> {
        let indices = self.target_monitor_indices(target_monitor);
        let mut changed = false;
        for idx in indices {
            let Some(m) = self.monitors.get_mut(idx) else {
                continue;
            };
            if m.disabled || m.is_internal {
                continue;
            }
            if !m.inputs.is_empty() && !m.inputs.iter().any(|inp| inp.code == input_code) {
                continue;
            }
            m.current_input = Some(input_code);
            let id = m.id.clone();
            if let Some(ipc) = self.ipc.as_ref() {
                ipc.set_input(id, input_code);
            }
            changed = true;
        }
        if changed {
            vec![DeferredAction::RenderPanel]
        } else {
            Vec::new()
        }
    }

    fn handle_hotkey_cycle_input(&mut self, target_monitor: Option<&str>) -> Vec<DeferredAction> {
        let indices = self.target_monitor_indices(target_monitor);
        let mut changed = false;
        for idx in indices {
            let Some(m) = self.monitors.get_mut(idx) else {
                continue;
            };
            if m.disabled || m.inputs.is_empty() {
                continue;
            }
            let next_idx = m
                .current_input
                .and_then(|cur| m.inputs.iter().position(|inp| inp.code == cur))
                .map(|pos| (pos + 1) % m.inputs.len())
                .unwrap_or(0);
            let next_code = m.inputs[next_idx].code;
            m.current_input = Some(next_code);
            let id = m.id.clone();
            if let Some(ipc) = self.ipc.as_ref() {
                ipc.set_input(id, next_code);
            }
            changed = true;
        }
        if changed {
            vec![DeferredAction::RenderPanel]
        } else {
            Vec::new()
        }
    }

    fn handle_hotkey_set_vcp(
        &mut self,
        vcp_code: Option<u8>,
        vcp_value: Option<u16>,
        target_monitor: Option<&str>,
    ) -> Vec<DeferredAction> {
        let allow_arbitrary = self.settings.allow_arbitrary_vcp;
        let Some(code) = vcp_code.filter(|&c| is_vcp_code_allowed(c, allow_arbitrary)) else {
            return Vec::new();
        };
        let val = vcp_value.unwrap_or(50);
        let indices = self.target_monitor_indices(target_monitor);
        let mut sent = false;
        for idx in indices {
            let Some(m) = self.monitors.get(idx) else {
                continue;
            };
            if m.disabled || m.is_internal {
                continue;
            }
            if let Some(ipc) = self.ipc.as_ref() {
                ipc.set_vcp_feature(m.id.clone(), code, val);
                sent = true;
            }
        }
        if sent {
            vec![DeferredAction::RenderPanel]
        } else {
            Vec::new()
        }
    }

    fn handle_hotkey_action(&mut self, hk: &RegisteredHotkey) -> Vec<DeferredAction> {
        match hk.action.as_str() {
            "brightness_up" => self.handle_hotkey_delta_target(1, hk.target_monitor.as_deref()),
            "brightness_down" => self.handle_hotkey_delta_target(-1, hk.target_monitor.as_deref()),
            "set_brightness" => {
                self.handle_hotkey_set_brightness(hk.brightness_value, hk.target_monitor.as_deref())
            }
            "cycle_brightness" => self.handle_hotkey_cycle_brightness(
                &hk.binding_id,
                &hk.cycle_presets,
                hk.target_monitor.as_deref(),
            ),
            "turn_off_displays" => {
                self.handle_hotkey_turn_off_displays(hk.target_monitor.as_deref())
            }
            "contrast_up" => self.handle_hotkey_contrast_delta(1, hk.target_monitor.as_deref()),
            "contrast_down" => self.handle_hotkey_contrast_delta(-1, hk.target_monitor.as_deref()),
            "volume_up" => self.handle_hotkey_volume_delta(1, hk.target_monitor.as_deref()),
            "volume_down" => self.handle_hotkey_volume_delta(-1, hk.target_monitor.as_deref()),
            "toggle_mute" => self.handle_hotkey_toggle_mute(hk.target_monitor.as_deref()),
            "set_input" => self.handle_hotkey_set_input(
                hk.input_code.unwrap_or(0x11),
                hk.target_monitor.as_deref(),
            ),
            "cycle_input" => self.handle_hotkey_cycle_input(hk.target_monitor.as_deref()),
            "set_vcp" => {
                self.handle_hotkey_set_vcp(hk.vcp_code, hk.vcp_value, hk.target_monitor.as_deref())
            }
            _ => Vec::new(),
        }
    }

    fn sync_scheduler_config(&mut self) {
        self.scheduler.config = build_scheduler_config(&self.settings);
    }

    fn cancel_transitions_for(&mut self, ids: &[String]) -> bool {
        let mut removed = false;
        for id in ids {
            if self.active_transitions.remove(id).is_some() {
                removed = true;
            }
        }
        removed
    }

    fn cancel_all_transitions(&mut self) -> bool {
        if self.active_transitions.is_empty() {
            false
        } else {
            self.active_transitions.clear();
            true
        }
    }

    fn stop_transition_timer_now(&mut self) {
        if self.transition_timer_interval_ms.take().is_some() && !self.panel_hwnd.is_invalid() {
            unsafe {
                let _ = KillTimer(self.panel_hwnd, TIMER_TRANSITION);
            }
        }
    }

    fn resolve_action_target_for_monitor(action: &ScheduledAction, m: &MonitorInfo) -> Option<u8> {
        if let Some(LerpResult::Individual { monitors, .. }) = action.lerp.as_ref()
            && let Some(&v) = monitors.get(&m.key).or_else(|| monitors.get(&m.id))
        {
            return Some(v.min(100));
        }
        if let Some(&v) = action
            .event
            .event
            .monitors
            .get(&m.key)
            .or_else(|| action.event.event.monitors.get(&m.id))
        {
            return if v < 0 {
                None
            } else {
                Some(v.clamp(0, 100) as u8)
            };
        }
        if let Some(LerpResult::Linked(v) | LerpResult::Individual { linked: v, .. }) =
            action.lerp.as_ref()
        {
            return Some((*v).min(100));
        }
        Some(action.event.event.brightness.min(100))
    }

    fn apply_scheduled_action(&mut self, action: &ScheduledAction) -> Vec<DeferredAction> {
        let mut changed = false;
        let mut need_timer_sync = false;
        let instant = action.instant || action.speed == AdjustmentSpeed::Instant;

        for idx in 0..self.monitors.len() {
            let (id, cur_b, disabled, target_opt) = {
                let m = &self.monitors[idx];
                (
                    m.id.clone(),
                    m.brightness,
                    m.disabled,
                    Self::resolve_action_target_for_monitor(action, m),
                )
            };
            if disabled {
                continue;
            }
            let Some(target) = target_opt else {
                continue;
            };
            if cur_b == target {
                if self.active_transitions.remove(&id).is_some() {
                    need_timer_sync = true;
                }
                continue;
            }
            if instant {
                if self.active_transitions.remove(&id).is_some() {
                    need_timer_sync = true;
                }
                if self.dispatch_brightness_route(idx, target, true) {
                    changed = true;
                }
            } else {
                let step = compute_transition_step(cur_b, target, action.speed);
                if self.dispatch_brightness_route(idx, step.next_brightness, true) {
                    changed = true;
                    if step.done {
                        if self.active_transitions.remove(&id).is_some() {
                            need_timer_sync = true;
                        }
                    } else {
                        self.active_transitions.insert(id, (target, action.speed));
                        need_timer_sync = true;
                    }
                } else if self.active_transitions.remove(&id).is_some() {
                    need_timer_sync = true;
                }
            }
        }

        let mut actions = Vec::new();
        if need_timer_sync {
            actions.push(DeferredAction::SyncTransitionTimer);
        }
        if changed {
            self.idle_controller.reset();
            self.update_tray_tooltip();
            actions.push(DeferredAction::RenderPanel);
            actions.push(DeferredAction::RenderSettings);
        }
        actions
    }

    fn step_active_transitions(&mut self) -> Vec<DeferredAction> {
        if self.active_transitions.is_empty() {
            return vec![DeferredAction::SyncTransitionTimer];
        }
        let entries: Vec<(String, u8, AdjustmentSpeed)> = self
            .active_transitions
            .iter()
            .map(|(id, &(target, speed))| (id.clone(), target, speed))
            .collect();
        let mut changed = false;
        let mut completed_any = false;

        for (id, target, speed) in entries {
            let Some(idx) = self.monitors.iter().position(|m| m.id == id) else {
                self.active_transitions.remove(&id);
                completed_any = true;
                continue;
            };
            if self.monitors[idx].disabled {
                self.active_transitions.remove(&id);
                completed_any = true;
                continue;
            }
            let cur = self.monitors[idx].brightness;
            let step = compute_transition_step(cur, target, speed);
            if step.next_brightness != cur {
                if self.dispatch_brightness_route(idx, step.next_brightness, true) {
                    changed = true;
                } else {
                    self.active_transitions.remove(&id);
                    completed_any = true;
                    continue;
                }
            }
            if step.done {
                self.active_transitions.remove(&id);
                completed_any = true;
            }
        }

        let mut actions = Vec::new();
        if completed_any {
            actions.push(DeferredAction::SyncTransitionTimer);
        }
        let all_done = self.active_transitions.is_empty();
        if changed || (completed_any && all_done) {
            self.request_tray_update(all_done);
        }
        if changed {
            actions.push(DeferredAction::RenderPanel);
        }
        actions
    }

    fn apply_catchup_scheduled_action(&mut self, action: &ScheduledAction) -> Vec<DeferredAction> {
        let mode = to_arbitration_mode(self.settings.automation_priority);
        let sensor_target = self.sensor_target_from_lux(self.current_lux);
        match mode {
            ArbitrationMode::LightSensorWithScheduleFallback => {
                if sensor_target.is_some() {
                    Vec::new()
                } else {
                    self.apply_scheduled_action(action)
                }
            }
            ArbitrationMode::ScheduleOverridesLightSensor => self.apply_scheduled_action(action),
            ArbitrationMode::ScheduleCapsLightSensor => {
                if let Some(s_target) = sensor_target {
                    let now = Instant::now();
                    let mut actions = Vec::new();
                    if self.cancel_all_transitions() {
                        actions.push(DeferredAction::SyncTransitionTimer);
                    }
                    let mut changed = false;
                    for idx in 0..self.monitors.len() {
                        if self.monitors[idx].disabled {
                            continue;
                        }
                        let sched_cap =
                            Self::resolve_action_target_for_monitor(action, &self.monitors[idx]);
                        if let Some(target) =
                            arbitrate_automation_target(mode, Some(s_target), sched_cap)
                            && self.apply_sensor_target_to_monitor(idx, target, now)
                        {
                            changed = true;
                        }
                    }
                    if changed {
                        self.idle_controller.reset();
                        self.update_tray_tooltip();
                        actions.push(DeferredAction::RenderPanel);
                        actions.push(DeferredAction::RenderSettings);
                    }
                    actions
                } else {
                    self.apply_scheduled_action(action)
                }
            }
        }
    }

    fn run_startup_schedule_check(&mut self) -> Vec<DeferredAction> {
        if self.is_automation_paused_now()
            || self.idle_controller.is_dimmed()
            || !self.settings.adjustment_times.iter().any(|r| r.enabled)
        {
            return Vec::new();
        }
        let snap = windows_local_time_snapshot();
        if let Some(action) = self
            .scheduler
            .on_startup_with_tz(&snap, windows_utc_offset_minutes)
        {
            self.apply_catchup_scheduled_action(&action)
        } else {
            Vec::new()
        }
    }

    fn run_wake_catchup_check(&mut self) -> Vec<DeferredAction> {
        if self.is_automation_paused_now()
            || self.idle_controller.is_dimmed()
            || !self.settings.check_time_at_startup_after_sleep
            || !self.settings.adjustment_times.iter().any(|r| r.enabled)
        {
            return Vec::new();
        }
        let snap = windows_local_time_snapshot();
        if let Some(action) = self.scheduler.on_resume_after_sleep_with_tz(
            &snap,
            windows_utc_offset_minutes,
            self.settings.wake_catchup_window_minutes,
        ) {
            self.apply_catchup_scheduled_action(&action)
        } else {
            Vec::new()
        }
    }

    fn run_forced_time_check(&mut self) -> Vec<DeferredAction> {
        if !self.settings.adjustment_times.iter().any(|r| r.enabled) {
            return Vec::new();
        }
        let snap = windows_local_time_snapshot();
        if let Some(action) = self.scheduler.evaluate_tick_with_tz(
            &snap,
            windows_utc_offset_minutes,
            TickOptions {
                force: true,
                instant: true,
                paused: self.is_automation_paused_now(),
                user_idle_dimmed: self.idle_controller.is_dimmed(),
            },
        ) {
            self.apply_scheduled_action(&action)
        } else {
            Vec::new()
        }
    }

    fn sensor_target_from_lux(&self, lux: Option<f64>) -> Option<u8> {
        if !self.settings.light_sensor.enabled {
            return None;
        }
        let cfg = &self.settings.light_sensor;
        lux.map(|l| {
            evaluate_light_sensor_curve(
                l,
                &cfg.curve,
                cfg.min_lux,
                cfg.max_lux,
                cfg.min_brightness,
                cfg.max_brightness,
            )
        })
    }

    fn drain_light_sensor_readings(&mut self) -> Vec<DeferredAction> {
        let mut latest: Option<Result<f64, SensorError>> = None;
        if let Some(worker) = self.light_sensor_worker.as_ref() {
            while let Some(reading) = worker.try_recv() {
                latest = Some(reading);
            }
        }
        let Some(reading) = latest else {
            return Vec::new();
        };
        let prev_backoff_level = self.light_sensor_error_backoff_level;
        let (next_lux, next_err) = match reading {
            Ok(raw_lux) => match self.lux_smoother.push(raw_lux) {
                Some(smoothed) => {
                    self.light_sensor_error_backoff_level = 0;
                    (Some(smoothed), None)
                }
                None => {
                    self.lux_smoother.reset();
                    (None, Some(SensorError::InvalidReading(raw_lux)))
                }
            },
            Err(err) => {
                if matches!(
                    err,
                    SensorError::Unavailable | SensorError::PermissionDenied
                ) {
                    self.light_sensor_error_backoff_level = self
                        .light_sensor_error_backoff_level
                        .saturating_add(1)
                        .min(16);
                }
                self.lux_smoother.reset();
                (None, Some(err))
            }
        };
        let base_ms = effective_light_sensor_polling_ms(self.settings.light_sensor.polling_ms);
        let backoff_changed = effective_light_sensor_backoff_ms(base_ms, prev_backoff_level)
            != effective_light_sensor_backoff_ms(base_ms, self.light_sensor_error_backoff_level);
        let ui_changed = self.current_lux != next_lux || self.current_sensor_error != next_err;
        self.current_lux = next_lux;
        self.current_sensor_error = next_err;

        if ui_changed && self.settings_tab == SettingsTab::LightSensor {
            self.invalidate_settings();
            if self.sensor_a11y_throttle.should_announce(
                self.current_lux,
                self.current_sensor_error.as_ref(),
                Instant::now(),
            ) {
                self.schedule_a11y_sync(A11yWindowKind::Settings);
            }
        }

        let mut acts = Vec::new();
        if backoff_changed {
            acts.push(DeferredAction::SyncAutomationTimer);
        }
        if self
            .lifecycle
            .is_automation_paused(self.settings.disable_on_lock_screen)
        {
            return acts;
        }
        let sensor_target = self.sensor_target_from_lux(self.current_lux);
        acts.extend(self.apply_automation_arbitration(sensor_target));
        acts
    }

    fn run_automation_tick(&mut self) -> Vec<DeferredAction> {
        if self
            .lifecycle
            .is_automation_paused(self.settings.disable_on_lock_screen)
        {
            return Vec::new();
        }
        if self
            .pending_wake_catchup
            .is_some_and(|since| since.elapsed() > WAKE_CATCHUP_TIMEOUT)
        {
            self.pending_wake_catchup = None;
        }

        let sensor_target = self.sensor_target_from_lux(self.current_lux);
        self.apply_automation_arbitration(sensor_target)
    }

    fn apply_sensor_target_to_monitor(&mut self, idx: usize, target: u8, now: Instant) -> bool {
        let Some(m) = self.monitors.get(idx) else {
            return false;
        };
        if m.disabled {
            return false;
        }
        let monitor_id = m.id.clone();
        if !should_apply_sensor_target(
            &monitor_id,
            target,
            self.current_lux,
            now,
            &self.last_sensor_target,
            &mut self.manual_sensor_overrides,
        ) {
            return false;
        }
        if self.monitors[idx].brightness != target {
            if self.dispatch_brightness_route(idx, target, true) {
                self.last_sensor_target.insert(monitor_id, target);
                return true;
            }
        } else {
            self.last_sensor_target.insert(monitor_id, target);
        }
        false
    }

    fn apply_automation_arbitration(&mut self, sensor_target: Option<u8>) -> Vec<DeferredAction> {
        let paused = self.is_automation_paused_now();
        let user_idle_dimmed = self.idle_controller.is_dimmed();
        if paused || user_idle_dimmed {
            return Vec::new();
        }
        let tick_opts = TickOptions {
            force: false,
            instant: false,
            paused,
            user_idle_dimmed,
        };
        let has_schedule = self.settings.adjustment_times.iter().any(|r| r.enabled);
        let snap = windows_local_time_snapshot();
        let mode = to_arbitration_mode(self.settings.automation_priority);
        let now = Instant::now();

        match mode {
            ArbitrationMode::LightSensorWithScheduleFallback => {
                if let Some(target) = sensor_target {
                    let mut actions = Vec::new();
                    if self.cancel_all_transitions() {
                        actions.push(DeferredAction::SyncTransitionTimer);
                    }
                    let mut changed = false;
                    for idx in 0..self.monitors.len() {
                        if self.apply_sensor_target_to_monitor(idx, target, now) {
                            changed = true;
                        }
                    }
                    if changed {
                        self.update_tray_tooltip();
                        actions.push(DeferredAction::RenderPanel);
                        actions.push(DeferredAction::RenderSettings);
                    }
                    actions
                } else if has_schedule {
                    if let Some(action) = self.scheduler.evaluate_tick_with_tz(
                        &snap,
                        windows_utc_offset_minutes,
                        tick_opts,
                    ) {
                        self.apply_scheduled_action(&action)
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                }
            }
            ArbitrationMode::ScheduleOverridesLightSensor => {
                if has_schedule {
                    if let Some(action) = self.scheduler.evaluate_tick_with_tz(
                        &snap,
                        windows_utc_offset_minutes,
                        tick_opts,
                    ) {
                        self.apply_scheduled_action(&action)
                    } else {
                        Vec::new()
                    }
                } else if let Some(target) = sensor_target {
                    let mut changed = false;
                    for idx in 0..self.monitors.len() {
                        if self.apply_sensor_target_to_monitor(idx, target, now) {
                            changed = true;
                        }
                    }
                    if changed {
                        self.update_tray_tooltip();
                        vec![DeferredAction::RenderPanel, DeferredAction::RenderSettings]
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                }
            }
            ArbitrationMode::ScheduleCapsLightSensor => {
                if let Some(s_target) = sensor_target {
                    let cap_action = if has_schedule {
                        self.scheduler
                            .active_action_with_tz(&snap, windows_utc_offset_minutes)
                    } else {
                        None
                    };
                    let mut actions = Vec::new();
                    if self.cancel_all_transitions() {
                        actions.push(DeferredAction::SyncTransitionTimer);
                    }
                    let mut changed = false;
                    for idx in 0..self.monitors.len() {
                        if self.monitors[idx].disabled {
                            continue;
                        }
                        let sched_cap = cap_action.as_ref().and_then(|a| {
                            Self::resolve_action_target_for_monitor(a, &self.monitors[idx])
                        });
                        if let Some(target) =
                            arbitrate_automation_target(mode, Some(s_target), sched_cap)
                            && self.apply_sensor_target_to_monitor(idx, target, now)
                        {
                            changed = true;
                        }
                    }
                    if changed {
                        self.update_tray_tooltip();
                        actions.push(DeferredAction::RenderPanel);
                        actions.push(DeferredAction::RenderSettings);
                    }
                    actions
                } else if has_schedule {
                    if let Some(action) = self.scheduler.evaluate_tick_with_tz(
                        &snap,
                        windows_utc_offset_minutes,
                        TickOptions::default(),
                    ) {
                        self.apply_scheduled_action(&action)
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                }
            }
        }
    }

    fn trigger_update_action(&mut self) {
        match self.update_status.clone() {
            UpdateStatus::Checking
            | UpdateStatus::Downloading { .. }
            | UpdateStatus::ReadyToInstall { .. } => {}
            UpdateStatus::Available { manifest } => {
                self.start_update_download(manifest);
            }
            UpdateStatus::Idle | UpdateStatus::UpToDate { .. } | UpdateStatus::Error(_) => {
                self.start_update_check();
            }
        }
    }

    fn start_update_check(&mut self) {
        self.update_status = UpdateStatus::Checking;
        let (tx, rx) = mpsc::channel::<UpdateStatus>();
        self.update_rx = Some(rx);
        let hwnd_val = self.panel_hwnd.0 as isize;
        std::thread::Builder::new()
            .name("tt-update-check".into())
            .spawn(move || {
                let status = match check_for_updates(DEFAULT_FEED_URL, APP_VERSION) {
                    Ok(Some(manifest)) => UpdateStatus::Available { manifest },
                    Ok(None) => UpdateStatus::UpToDate {
                        current: APP_VERSION.to_string(),
                    },
                    Err(e) => UpdateStatus::Error(e.to_string()),
                };
                let _ = tx.send(status);
                post_update_wakeup(hwnd_val);
            })
            .ok();
    }

    fn start_update_download(&mut self, manifest: UpdateManifest) {
        let Some(asset) = select_portable_asset(&manifest).cloned() else {
            self.update_status = UpdateStatus::Error("no portable asset in manifest".into());
            return;
        };
        let dest_dir = self.storage_paths.updates_dir();
        let version = manifest.version.clone();
        self.update_status = UpdateStatus::Downloading {
            version: version.clone(),
            percent: 0,
        };
        let (tx, rx) = mpsc::channel::<UpdateStatus>();
        self.update_rx = Some(rx);
        let hwnd_val = self.panel_hwnd.0 as isize;
        std::thread::Builder::new()
            .name("tt-update-dl".into())
            .spawn(move || {
                let tx_prog = tx.clone();
                let ver_prog = version.clone();
                let result = download_and_verify(&asset, &dest_dir, move |pct| {
                    let _ = tx_prog.send(UpdateStatus::Downloading {
                        version: ver_prog.clone(),
                        percent: pct,
                    });
                    post_update_wakeup(hwnd_val);
                });
                let status = match result {
                    Ok(path) => UpdateStatus::ReadyToInstall { version, path },
                    Err(e) => UpdateStatus::Error(e.to_string()),
                };
                let _ = tx.send(status);
                post_update_wakeup(hwnd_val);
            })
            .ok();
    }

    fn drain_update_events(&mut self) -> bool {
        let mut updates = Vec::new();
        if let Some(rx) = self.update_rx.as_ref() {
            while let Ok(st) = rx.try_recv() {
                updates.push(st);
            }
        }
        let mut quit = false;
        for st in updates {
            let clear_rx = matches!(
                st,
                UpdateStatus::UpToDate { .. }
                    | UpdateStatus::Available { .. }
                    | UpdateStatus::ReadyToInstall { .. }
                    | UpdateStatus::Error(_)
            );
            if let UpdateStatus::ReadyToInstall { ref path, .. } = st
                && let Ok(exe) = std::env::current_exe()
                && let Some(dir) = exe.parent()
            {
                let exe_name = exe
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("twinkle-tray-rs.exe");
                let pid = std::process::id();
                if let Ok(script) = write_apply_script(path, dir, exe_name, pid) {
                    let _ = std::process::Command::new("powershell.exe")
                        .args([
                            "-NoProfile",
                            "-ExecutionPolicy",
                            "Bypass",
                            "-WindowStyle",
                            "Hidden",
                            "-File",
                            &script.to_string_lossy(),
                        ])
                        .spawn();
                    quit = true;
                }
            }
            self.update_status = st;
            if clear_rx {
                self.update_rx = None;
            }
        }
        quit
    }

    fn start_diagnostic_report(&mut self) {
        if self.report_rx.is_some() {
            return;
        }
        self.report_status = Some("Generating report...".to_string());
        let (tx, rx) = mpsc::channel::<Result<std::path::PathBuf, String>>();
        self.report_rx = Some(rx);
        let hwnd_val = self.panel_hwnd.0 as isize;
        let storage_paths = self.storage_paths.clone();
        let worker_status = self.worker_status;
        let recent_stderr = self
            .ipc
            .as_ref()
            .map(|ipc| ipc.recent_stderr())
            .unwrap_or_default();
        let mut settings_redacted = self.settings.clone();
        if settings_redacted.udp_auth_token.is_some() {
            settings_redacted.udp_auth_token = Some("<redacted>".to_string());
        }
        let settings_json = serde_json::to_string_pretty(&settings_redacted)
            .unwrap_or_else(|e| format!("<failed to serialize settings: {e}>"));

        std::thread::Builder::new()
            .name("tt-diag-report".into())
            .spawn(move || {
                let result = generate_diagnostic_report_file(
                    &storage_paths,
                    worker_status,
                    &recent_stderr,
                    &settings_json,
                );
                let _ = tx.send(result);
                unsafe {
                    let _ = PostMessageW(
                        HWND(hwnd_val as *mut _),
                        WM_APP_REPORT,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            })
            .ok();
    }

    fn drain_report_events(&mut self) {
        let mut last = None;
        if let Some(rx) = self.report_rx.as_ref() {
            while let Ok(res) = rx.try_recv() {
                last = Some(res);
            }
        }
        if let Some(res) = last {
            self.report_rx = None;
            self.report_status = Some(match res {
                Ok(path) => {
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("diagnostic-report.txt");
                    format!("Saved: {name}")
                }
                Err(err) => format!("Report failed: {err}"),
            });
        }
    }

    fn toggle_in_vec(vec: &mut Vec<String>, id: &str) {
        if let Some(pos) = vec.iter().position(|x| x == id) {
            vec.remove(pos);
        } else {
            vec.push(id.to_string());
        }
    }
}

fn generate_diagnostic_report_file(
    storage_paths: &StoragePaths,
    worker_status: WorkerStatus,
    recent_stderr: &[String],
    settings_json: &str,
) -> Result<std::path::PathBuf, String> {
    use std::fmt::Write as _;
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let logs_dir = storage_paths.logs_dir();
    std::fs::create_dir_all(&logs_dir).map_err(|e| format!("create logs dir: {e}"))?;

    let epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let report_path = logs_dir.join(format!("diagnostic-report-{epoch}.txt"));

    let mut out = String::new();
    let _ = writeln!(out, "=== Twinkle Tray Rust Diagnostic Report ===");
    let _ = writeln!(
        out,
        "Timestamp (UTC): {}",
        format_utc_timestamp(std::time::SystemTime::now())
    );
    let _ = writeln!(out, "App Version: {APP_VERSION}");
    let _ = writeln!(out, "Worker Status: {worker_status:?}");
    let _ = writeln!(out, "Storage Dir: {}", storage_paths.base_dir.display());
    let _ = writeln!(out);

    let sentinel = DdcSentinel::new(storage_paths.sentinel_file()).was_previous_run_unstable();
    let quarantine = DdcQuarantine::new(storage_paths.quarantine_file()).load();
    let _ = writeln!(out, "--- DDC/CI Sentinel & Quarantine ---");
    let _ = writeln!(out, "Sentinel: {sentinel:?}");
    let _ = writeln!(out, "Quarantined monitors ({}):", quarantine.len());
    for entry in &quarantine {
        let _ = writeln!(
            out,
            "  - {} (epoch_ms={}, operation={})",
            entry.monitor_id, entry.timestamp_epoch_ms, entry.operation
        );
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "--- tt-monitor --probe ---");
    if let Some(exe) = find_worker_exe() {
        match std::process::Command::new(&exe)
            .arg("--probe")
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            Ok(output) => {
                let _ = writeln!(out, "Exit Status: {}", output.status);
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                if !stdout.trim().is_empty() {
                    let _ = writeln!(out, "[stdout]\n{}", stdout.trim_end());
                }
                if !stderr.trim().is_empty() {
                    let _ = writeln!(out, "[stderr]\n{}", stderr.trim_end());
                }
            }
            Err(err) => {
                let _ = writeln!(out, "Failed to run {}: {err}", exe.display());
            }
        }
    } else {
        let _ = writeln!(out, "tt-monitor.exe not found.");
    }
    let _ = writeln!(out);

    let _ = writeln!(
        out,
        "--- Recent Worker Stderr ({}) ---",
        recent_stderr.len()
    );
    for line in recent_stderr {
        let _ = writeln!(out, "{line}");
    }
    let _ = writeln!(out);

    let recent_logs = default_logger().read_recent_lines(100);
    let _ = writeln!(out, "--- Recent App/Worker Log ({}) ---", recent_logs.len());
    for line in &recent_logs {
        let _ = writeln!(out, "{line}");
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "--- Settings (Redacted) ---");
    let _ = writeln!(out, "{settings_json}");

    std::fs::write(&report_path, out).map_err(|e| format!("write report: {e}"))?;
    default_logger().info(
        "tt-app",
        &format!("diagnostic report written to {}", report_path.display()),
    );
    Ok(report_path)
}

fn open_external_url(url: &str) {
    let wide_url: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide_url.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

/// Central registry of all translation keys referenced by `build_panel_strings`,
/// `build_tray_labels`, and `build_rename_dialog_strings`.
///
/// Every constant listed here is included in `ALL` and validated against `Catalog::load("en")`
/// in unit tests so missing or misspelled keys fail `cargo test` immediately.
const UI_I18N_KEYS: &[&str] = &[
    "PANEL_TITLE",
    "GENERIC_NO_DISPLAYS",
    "TT_RETRY_LABEL",
    "TT_MOCK_SUFFIX",
    "TT_CONNECTING_SUFFIX",
    "TT_OFFLINE_SUFFIX",
    "PANEL_LABEL_CONTRAST",
    "PANEL_LABEL_VOLUME",
    "SETTINGS_FEATURES_SDR_BRIGHTNESS",
    "PANEL_LABEL_INPUTS",
    "PANEL_BUTTON_TURN_OFF_DISPLAYS",
    "PANEL_BUTTON_LINK_LEVELS",
    "GENERIC_REFRESH_DISPLAYS",
    "SETTINGS_TITLE",
    "SETTINGS_SIDEBAR_GENERAL",
    "SETTINGS_SIDEBAR_MONITORS",
    "SETTINGS_SIDEBAR_FEATURES",
    "SETTINGS_SIDEBAR_TIME",
    "SETTINGS_SIDEBAR_HOTKEYS",
    "SETTINGS_SIDEBAR_LIGHT_SENSOR",
    "TT_NAV_ABOUT",
    "GENERIC_CLOSE",
    "PANEL_LABEL_BRIGHTNESS",
    "GENERIC_MINIMUM",
    "GENERIC_MAXIMUM",
    "TT_RAW_LABEL",
    "TT_HIDE_LABEL",
    "TT_HIDDEN_LABEL",
    "TT_DDC_ON_LABEL",
    "TT_DDC_OFF_LABEL",
    "TT_HDR_SDR_LABEL",
    "TT_GAMMA_LABEL",
    "SETTINGS_MONITORS_EXTEND_MINIMUM_TITLE",
    "SETTINGS_TIME_ADD",
    "SETTINGS_LIGHT_SENSOR_ENABLE",
    "SETTINGS_LIGHT_SENSOR_TYPE_TITLE",
    "SETTINGS_LIGHT_SENSOR_TYPE_WINDOWS",
    "SETTINGS_LIGHT_SENSOR_TYPE_FAKE",
    "TT_MIN_LUX_LABEL",
    "TT_MAX_LUX_LABEL",
    "TT_MIN_BRIGHT_LABEL",
    "TT_MAX_BRIGHT_LABEL",
    "TT_NO_RULES_HINT",
    "TT_ABOUT_SUBTITLE",
    "TT_MEMORY_TITLE",
    "TT_CURRENT_READING_LABEL",
    "TT_UNAVAILABLE_LABEL",
    "TT_STORAGE_LABEL",
    "TT_UPDATES_TITLE",
    "TT_CHECK_UPDATES_LABEL",
    "TT_UPDATE_AVAILABLE_LABEL",
    "TT_UP_TO_DATE_LABEL",
    "TT_SLEEP_ACTION_LABEL",
    "TT_SLEEP_WINDOWS_LABEL",
    "TT_SLEEP_MONITOR_POWER_LABEL",
    "SETTINGS_GENERAL_TRAY_ICON_TITLE",
    "TT_TRAY_SUN_LABEL",
    "TT_TRAY_PERCENT_LABEL",
    "TT_OPEN_SETTINGS_LABEL",
    "SETTINGS_GENERAL_RESET_BUTTON",
    "SETTINGS_HOTKEYS_ADD",
    "TT_VCP_AUTO_LABEL",
    "TT_SUN_FIXED_LABEL",
    "TT_HOTKEY_STEP_LABEL",
    "SETTINGS_HOTKEYS_BREAK_TITLE",
    "TT_OVERLAY_TIMEOUT_LABEL",
    "TT_TASKBAR_POS_LABEL",
    "TT_LAT_LABEL",
    "TT_LON_LABEL",
    "TT_RENAME_LABEL",
    "SETTINGS_GENERAL_THEME_TITLE",
    "TT_THEME_SYSTEM_LABEL",
    "SETTINGS_GENERAL_THEME_DARK",
    "SETTINGS_GENERAL_THEME_LIGHT",
    "TT_BACKDROP_LABEL",
    "TT_BACKDROP_MICA_LABEL",
    "TT_BACKDROP_ACRYLIC_LABEL",
    "TT_BACKDROP_SOLID_LABEL",
    "TT_OVERLAY_STYLE_LABEL",
    "TT_OVERLAY_WIN11_LABEL",
    "TT_OVERLAY_CLASSIC_LABEL",
    "TT_TASKBAR_AUTO_LABEL",
    "TT_TASKBAR_BOTTOM_LABEL",
    "TT_TASKBAR_TOP_LABEL",
    "TT_TASKBAR_LEFT_LABEL",
    "TT_TASKBAR_RIGHT_LABEL",
    "SETTINGS_GENERAL_STARTUP",
    "TT_SHOW_PERCENTAGE_LABEL",
    "TT_COMPACT_PANEL_LABEL",
    "TT_HIDE_CLOSED_LID_LABEL",
    "TT_HARDWARE_RENDERING_LABEL",
    "TT_USE_MOCK_LABEL",
    "TT_SCROLL_STEP_LABEL",
    "TT_FEAT_CONTRAST_DESC",
    "TT_FEAT_VOLUME_DESC",
    "TT_FEAT_INPUT_DESC",
    "TT_FEAT_POWER_DESC",
    "TT_SUN_SUNRISE_LABEL",
    "TT_SUN_SUNSET_LABEL",
    "TT_SUN_GOLDEN_HOUR_LABEL",
    "TT_SUN_DUSK_LABEL",
    "TT_DEFAULT_HOTKEYS_TITLE",
    "TT_DEFAULT_HOTKEYS_DESC",
    "TT_SENSOR_POLL_LABEL",
    "TT_MEM_UI_LABEL",
    "TT_MEM_WORKER_LABEL",
    "TT_MEM_TOTAL_LABEL",
    "TT_MEM_ACTIVE_UNIT",
    "TT_MEM_PRIVATE_UNIT",
    "TT_WORKER_MOCK_LABEL",
    "TT_WORKER_CONNECTING_LABEL",
    "SETTINGS_GENERAL_REPORT_TITLE",
    "TT_REENABLE_DDC_LABEL",
    "GENERIC_DISMISS",
    "SETTINGS_GENERAL_LANGUAGE_TITLE",
    "TT_LANGUAGE_SYSTEM",
    "TT_CONFIRM_RESET",
    "GENERIC_CANCEL",
    "INTRO_TITLE",
    "INTRO_INSTRUCTIONS",
    "TT_INTRO_DIAGRAM_CAPTION",
    "TT_INTRO_OPEN_PANEL",
    "TT_INTRO_GOT_IT",
    "GENERIC_NO_COMPATIBLE_DISPLAYS",
    "TT_EMPTY_DDC_OSD_HINT",
    "TT_EMPTY_ALL_HIDDEN",
    "TT_EMPTY_OPEN_SETTINGS",
    "TT_TROUBLESHOOTING_LINK",
    "TT_ABOUT_SHOW_INTRO",
    "TT_TIME_TRANSITION_LABEL",
    "GENERIC_SPEED_INSTANT",
    "GENERIC_SPEED_SLOW",
    "GENERIC_SPEED_NORMAL",
    "GENERIC_SPEED_FAST",
    "GENERIC_SPEED_VERY_FAST",
    "SETTINGS_TIME_ANIMATE_TITLE",
    "TT_TIME_SENSOR_MODE_LABEL",
    "TT_TIME_PRIORITY_SENSOR_FALLBACK",
    "TT_TIME_PRIORITY_SCHEDULE_FIRST",
    "TT_TIME_PRIORITY_SCHEDULE_CAPS",
    "TT_TIME_WAKE_CATCHUP_LABEL",
    "TT_HOTKEY_ACTION_UP",
    "TT_HOTKEY_ACTION_DOWN",
    "TT_HOTKEY_ACTION_SET",
    "TT_HOTKEY_ACTION_CYCLE",
    "TT_HOTKEY_ACTION_TOGGLE_PANEL",
    "TT_HOTKEY_ACTION_DISPLAYS_OFF",
    "TT_HOTKEY_ESC_CANCEL",
    "SETTINGS_HOTKEYS_PRESS_KEYS_HINT",
    "TT_HOTKEY_CLICK_TO_BIND",
    "GENERIC_ALL_DISPLAYS",
    "SETTINGS_LIGHT_SENSOR_WINDOWS_NOT_FOUND",
    "TT_SENSOR_ERR_PERMISSION_DENIED",
    "TT_SENSOR_ERR_DISCONNECTED",
    "TT_SENSOR_ERR_INVALID_READING",
    "TT_SENSOR_ERR_READ_FAILED",
    "TT_TRAY_SHOW_PANEL",
    "TT_TRAY_HIDE_PANEL",
    "GENERIC_QUIT",
    "SETTINGS_MONITORS_RENAME_TITLE",
    "SETTINGS_MONITORS_ENTER_NAME",
    "GENERIC_OK",
    "GENERIC_CLEAR",
    "TT_MUTE_LABEL",
    "TT_MONITOR_LABEL",
    "TT_MOVE_UP_LABEL",
    "TT_MOVE_DOWN_LABEL",
    "SETTINGS_FEATURES_ADD_VCP",
    "TT_TIME_RULE_LABEL",
    "TT_TIME_LABEL",
    "TT_SOLAR_TRIGGER_LABEL",
    "SETTINGS_TIME_REMOVE",
    "TT_ENABLED_LABEL",
    "TT_HOTKEY_LABEL",
    "SETTINGS_HOTKEY_ACTION",
    "SETTINGS_HOTKEY_TARGET",
    "SETTINGS_HOTKEY_VALUE",
    "SETTINGS_HOTKEYS_REMOVE",
    "TT_OVERLAY_TITLE",
    "TT_DECREASE_LABEL",
    "TT_INCREASE_LABEL",
    "TT_RESET_CONFIRM_PROMPT",
    "TT_TASKBAR_SCROLL_LABEL",
    "TT_TASKBAR_SCROLL_OFF_LABEL",
    "TT_TASKBAR_SCROLL_TRAY_LABEL",
    "TT_TASKBAR_SCROLL_FULL_LABEL",
    "TT_INVERT_SCROLL_LABEL",
    "TT_TRAY_MIDDLE_CLICK_LABEL",
    "TT_TRAY_MIDDLE_NONE_LABEL",
    "TT_TRAY_MIDDLE_TOGGLE_LABEL",
    "TT_TRAY_MIDDLE_SLEEP_LABEL",
    "TT_TRAY_MIDDLE_REFRESH_LABEL",
    "TT_SORT_BY_LAYOUT_LABEL",
    "SETTINGS_GENERAL_DIS_OVERLAY_TITLE",
    "SETTINGS_TIME_STARTUP_TITLE",
    "SETTINGS_TIME_SUN_GET",
    "SETTINGS_TIME_IDLE_TITLE",
    "SETTINGS_TIME_IDLE_FS_TITLE",
    "SETTINGS_TIME_IDLE_MEDIA_TITLE",
    "SETTINGS_TIME_LAT",
    "SETTINGS_TIME_LONG",
    "GENERIC_SAVE",
    "SETTINGS_GENERAL_BRIGHTNESS_STARTUP_TITLE",
    "SETTINGS_GENERAL_AUTOBRIGHT_TITLE",
    "SETTINGS_GENERAL_SKIP_APPLY_TITLE",
    "TT_AC_PROFILE_LABEL",
    "TT_AC_LEVEL_LABEL",
    "TT_BATTERY_PROFILE_LABEL",
    "TT_BATTERY_LEVEL_LABEL",
    "TT_EXTEND_MIN_BP_LABEL",
    "TT_CALIBRATION_LABEL",
    "TT_CAL_ADD_LABEL",
    "TT_CAL_IN_LABEL",
    "TT_CAL_OUT_LABEL",
    "TT_CAL_RESET_LABEL",
    "SETTINGS_FEATURES_CUR_BRIGHTNESS_TITLE",
    "SETTINGS_FEATURES_CUR_BRIGHTNESS_DESC",
];

fn build_panel_strings(catalog: &Catalog) -> PanelStrings {
    let pick = |key: &str, fallback: &'static str| -> Cow<'static, str> {
        debug_assert!(
            UI_I18N_KEYS.contains(&key),
            "translation key {key} must be listed in UI_I18N_KEYS"
        );
        let s = catalog.t(key);
        if !s.is_empty() {
            Cow::Owned(s.to_string())
        } else {
            Cow::Borrowed(fallback)
        }
    };
    PanelStrings {
        title: pick("PANEL_TITLE", "Twinkle Tray"),
        no_monitors: pick("GENERIC_NO_DISPLAYS", "No displays detected"),
        retry: pick("TT_RETRY_LABEL", "Retry"),
        mock_suffix: pick("TT_MOCK_SUFFIX", "Mock"),
        connecting_suffix: pick("TT_CONNECTING_SUFFIX", "Connecting"),
        offline_suffix: pick("TT_OFFLINE_SUFFIX", "Offline"),
        contrast_label: pick("PANEL_LABEL_CONTRAST", "Contrast"),
        volume_label: pick("PANEL_LABEL_VOLUME", "Volume"),
        sdr_label: pick("SETTINGS_FEATURES_SDR_BRIGHTNESS", "SDR White"),
        inputs_label: pick("PANEL_LABEL_INPUTS", "Inputs"),
        sleep_tooltip: pick("PANEL_BUTTON_TURN_OFF_DISPLAYS", "Turn off displays"),
        link_tooltip: pick("PANEL_BUTTON_LINK_LEVELS", "Link levels"),
        refresh_tooltip: pick("GENERIC_REFRESH_DISPLAYS", "Refresh displays"),
        settings_tooltip: pick("SETTINGS_TITLE", "Settings"),
        nav_general: pick("SETTINGS_SIDEBAR_GENERAL", "General"),
        nav_monitors: pick("SETTINGS_SIDEBAR_MONITORS", "Monitors"),
        nav_features: pick("SETTINGS_SIDEBAR_FEATURES", "Features"),
        nav_time: pick("SETTINGS_SIDEBAR_TIME", "Time Adjustments"),
        nav_hotkeys: pick("SETTINGS_SIDEBAR_HOTKEYS", "Hotkeys"),
        nav_sensor: pick("SETTINGS_SIDEBAR_LIGHT_SENSOR", "Light Sensor"),
        nav_about: pick("TT_NAV_ABOUT", "About & Memory"),
        close_label: pick("GENERIC_CLOSE", "Close"),
        brightness_label: pick("PANEL_LABEL_BRIGHTNESS", "Brightness"),
        min_label: pick("GENERIC_MINIMUM", "Min"),
        max_label: pick("GENERIC_MAXIMUM", "Max"),
        raw_label: pick("TT_RAW_LABEL", "Raw"),
        hide_label: pick("TT_HIDE_LABEL", "Hide"),
        hidden_label: pick("TT_HIDDEN_LABEL", "Hidden"),
        ddc_on_label: pick("TT_DDC_ON_LABEL", "DDC On"),
        ddc_off_label: pick("TT_DDC_OFF_LABEL", "DDC Off"),
        hdr_sdr_label: pick("TT_HDR_SDR_LABEL", "HDR SDR"),
        gamma_label: pick("TT_GAMMA_LABEL", "Gamma"),
        extend_min_label: pick("SETTINGS_MONITORS_EXTEND_MINIMUM_TITLE", "Extend Min"),
        add_rule_label: pick("SETTINGS_TIME_ADD", "Add a time"),
        enable_sensor_label: pick("SETTINGS_LIGHT_SENSOR_ENABLE", "Enable feature"),
        sensor_source_label: pick("SETTINGS_LIGHT_SENSOR_TYPE_TITLE", "Sensor type"),
        sensor_windows_label: pick("SETTINGS_LIGHT_SENSOR_TYPE_WINDOWS", "Windows Ambient"),
        sensor_fake_label: pick("SETTINGS_LIGHT_SENSOR_TYPE_FAKE", "Fake"),
        min_lux_label: pick("TT_MIN_LUX_LABEL", "Min Lux"),
        max_lux_label: pick("TT_MAX_LUX_LABEL", "Max Lux"),
        min_bright_label: pick("TT_MIN_BRIGHT_LABEL", "Min Bright"),
        max_bright_label: pick("TT_MAX_BRIGHT_LABEL", "Max Bright"),
        no_rules_hint: pick("TT_NO_RULES_HINT", "No time rules configured."),
        about_subtitle: pick(
            "TT_ABOUT_SUBTITLE",
            "Native Rust Win32 + Direct2D display brightness utility",
        ),
        memory_title: pick("TT_MEMORY_TITLE", "Memory Usage (Live)"),
        current_reading_label: pick("TT_CURRENT_READING_LABEL", "Current lux"),
        unavailable_label: pick("TT_UNAVAILABLE_LABEL", "unavailable"),
        storage_label: pick("TT_STORAGE_LABEL", "Storage"),
        updates_title: pick("TT_UPDATES_TITLE", "Software Updates"),
        check_updates_label: pick("TT_CHECK_UPDATES_LABEL", "Check for updates"),
        update_available_label: pick("TT_UPDATE_AVAILABLE_LABEL", "Update available"),
        up_to_date_label: pick("TT_UP_TO_DATE_LABEL", "Up to date"),
        sleep_action_label: pick("TT_SLEEP_ACTION_LABEL", "Sleep action"),
        sleep_windows_label: pick("TT_SLEEP_WINDOWS_LABEL", "Windows"),
        sleep_ddc_label: pick("TT_SLEEP_MONITOR_POWER_LABEL", "Monitor power"),
        tray_style_label: pick("SETTINGS_GENERAL_TRAY_ICON_TITLE", "Tray icon"),
        tray_sun_label: pick("TT_TRAY_SUN_LABEL", "Sun"),
        tray_percent_label: pick("TT_TRAY_PERCENT_LABEL", "Percent"),
        open_settings_label: pick("TT_OPEN_SETTINGS_LABEL", "Open settings file"),
        reset_settings_label: pick("SETTINGS_GENERAL_RESET_BUTTON", "Reset settings"),
        add_hotkey_label: pick("SETTINGS_HOTKEYS_ADD", "Add Hotkey"),
        vcp_auto_label: pick("TT_VCP_AUTO_LABEL", "Auto"),
        sun_fixed_label: pick("TT_SUN_FIXED_LABEL", "Fixed"),
        hotkey_step_label: pick("TT_HOTKEY_STEP_LABEL", "Hotkey step"),
        hotkeys_break_linked_label: pick(
            "SETTINGS_HOTKEYS_BREAK_TITLE",
            "Hotkeys break linked levels",
        ),
        overlay_timeout_label: pick("TT_OVERLAY_TIMEOUT_LABEL", "Overlay"),
        taskbar_pos_label: pick("TT_TASKBAR_POS_LABEL", "Taskbar"),
        lat_label: pick("TT_LAT_LABEL", "Lat"),
        lon_label: pick("TT_LON_LABEL", "Lon"),
        rename_label: pick("TT_RENAME_LABEL", "Rename"),
        theme_label: pick("SETTINGS_GENERAL_THEME_TITLE", "Theme"),
        theme_system_label: pick("TT_THEME_SYSTEM_LABEL", "System"),
        theme_dark_label: pick("SETTINGS_GENERAL_THEME_DARK", "Dark"),
        theme_light_label: pick("SETTINGS_GENERAL_THEME_LIGHT", "Light"),
        backdrop_label: pick("TT_BACKDROP_LABEL", "Backdrop"),
        backdrop_mica_label: pick("TT_BACKDROP_MICA_LABEL", "Mica"),
        backdrop_acrylic_label: pick("TT_BACKDROP_ACRYLIC_LABEL", "Acrylic"),
        backdrop_solid_label: pick("TT_BACKDROP_SOLID_LABEL", "Solid"),
        overlay_style_label: pick("TT_OVERLAY_STYLE_LABEL", "Overlay style"),
        overlay_win11_label: pick("TT_OVERLAY_WIN11_LABEL", "Win11"),
        overlay_classic_label: pick("TT_OVERLAY_CLASSIC_LABEL", "Classic"),
        taskbar_auto_label: pick("TT_TASKBAR_AUTO_LABEL", "Auto"),
        taskbar_bottom_label: pick("TT_TASKBAR_BOTTOM_LABEL", "Bottom"),
        taskbar_top_label: pick("TT_TASKBAR_TOP_LABEL", "Top"),
        taskbar_left_label: pick("TT_TASKBAR_LEFT_LABEL", "Left"),
        taskbar_right_label: pick("TT_TASKBAR_RIGHT_LABEL", "Right"),
        auto_launch_label: pick("SETTINGS_GENERAL_STARTUP", "Launch at startup"),
        linked_brightness_label: pick("PANEL_BUTTON_LINK_LEVELS", "Link levels"),
        show_percentage_label: pick("TT_SHOW_PERCENTAGE_LABEL", "Show numeric percentage"),
        compact_panel_label: pick("TT_COMPACT_PANEL_LABEL", "Compact panel layout"),
        hide_closed_lid_label: pick("TT_HIDE_CLOSED_LID_LABEL", "Hide closed laptop lid"),
        hardware_rendering_label: pick("TT_HARDWARE_RENDERING_LABEL", "Hardware rendering (GPU)"),
        use_mock_label: pick("TT_USE_MOCK_LABEL", "Use mock monitors"),
        scroll_step_label: pick("TT_SCROLL_STEP_LABEL", "Scroll step (%)"),
        taskbar_scroll_label: pick("TT_TASKBAR_SCROLL_LABEL", "Taskbar scroll"),
        taskbar_scroll_off_label: pick("TT_TASKBAR_SCROLL_OFF_LABEL", "Off"),
        taskbar_scroll_tray_label: pick("TT_TASKBAR_SCROLL_TRAY_LABEL", "Tray icon"),
        taskbar_scroll_full_label: pick("TT_TASKBAR_SCROLL_FULL_LABEL", "Taskbar"),
        invert_scroll_label: pick("TT_INVERT_SCROLL_LABEL", "Invert scroll direction"),
        disable_overlay_label: pick("SETTINGS_GENERAL_DIS_OVERLAY_TITLE", "Disable overlay"),
        apply_brightness_startup_label: pick(
            "SETTINGS_GENERAL_BRIGHTNESS_STARTUP_TITLE",
            "Apply brightness at startup",
        ),
        auto_apply_brightness_label: pick(
            "SETTINGS_GENERAL_AUTOBRIGHT_TITLE",
            "Auto-apply brightness",
        ),
        skip_auto_apply_label: pick(
            "SETTINGS_GENERAL_SKIP_APPLY_TITLE",
            "Skip auto-apply to specific monitors",
        ),
        ac_profile_label: pick("TT_AC_PROFILE_LABEL", "Plugged in (AC) brightness profile"),
        ac_level_label: pick("TT_AC_LEVEL_LABEL", "AC brightness (%)"),
        battery_profile_label: pick(
            "TT_BATTERY_PROFILE_LABEL",
            "On battery brightness profile",
        ),
        battery_level_label: pick("TT_BATTERY_LEVEL_LABEL", "Battery brightness (%)"),
        extend_min_bp_label: pick("TT_EXTEND_MIN_BP_LABEL", "Ext. min %"),
        calibration_label: pick("TT_CALIBRATION_LABEL", "Calibration"),
        cal_add_label: pick("TT_CAL_ADD_LABEL", "+ Point"),
        cal_in_label: pick("TT_CAL_IN_LABEL", "In"),
        cal_out_label: pick("TT_CAL_OUT_LABEL", "Out"),
        cal_reset_label: pick("TT_CAL_RESET_LABEL", "Reset"),
        tray_middle_click_label: pick("TT_TRAY_MIDDLE_CLICK_LABEL", "Tray middle-click"),
        tray_middle_none_label: pick("TT_TRAY_MIDDLE_NONE_LABEL", "None"),
        tray_middle_toggle_label: pick("TT_TRAY_MIDDLE_TOGGLE_LABEL", "Toggle panel"),
        tray_middle_sleep_label: pick("TT_TRAY_MIDDLE_SLEEP_LABEL", "Turn off displays"),
        tray_middle_refresh_label: pick("TT_TRAY_MIDDLE_REFRESH_LABEL", "Refresh monitors"),
        sort_by_layout_label: pick(
            "TT_SORT_BY_LAYOUT_LABEL",
            "Sort by Windows display layout",
        ),
        feat_contrast_title: pick("PANEL_LABEL_CONTRAST", "Contrast"),
        feat_contrast_desc: pick(
            "TT_FEAT_CONTRAST_DESC",
            "Show expandable contrast slider for external displays",
        ),
        feat_volume_title: pick("PANEL_LABEL_VOLUME", "Volume"),
        feat_volume_desc: pick(
            "TT_FEAT_VOLUME_DESC",
            "Control monitor speaker volume and mute toggle",
        ),
        feat_input_title: pick("PANEL_LABEL_INPUTS", "Inputs"),
        feat_input_desc: pick(
            "TT_FEAT_INPUT_DESC",
            "Show HDMI, DisplayPort, and USB-C input selector pills",
        ),
        feat_power_title: pick("PANEL_BUTTON_TURN_OFF_DISPLAYS", "Turn off displays"),
        feat_power_desc: pick(
            "TT_FEAT_POWER_DESC",
            "Show per-monitor and footer power-off buttons",
        ),
        feat_check_current_title: pick(
            "SETTINGS_FEATURES_CUR_BRIGHTNESS_TITLE",
            "Check Current Values",
        ),
        feat_check_current_desc: pick(
            "SETTINGS_FEATURES_CUR_BRIGHTNESS_DESC",
            "Always get the latest values from the monitor when opening the brightness panel.",
        ),
        sun_sunrise_label: pick("TT_SUN_SUNRISE_LABEL", "Sunrise"),
        sun_sunset_label: pick("TT_SUN_SUNSET_LABEL", "Sunset"),
        sun_golden_hour_label: pick("TT_SUN_GOLDEN_HOUR_LABEL", "Golden hr"),
        sun_dusk_label: pick("TT_SUN_DUSK_LABEL", "Dusk"),
        default_hotkeys_title: pick("TT_DEFAULT_HOTKEYS_TITLE", "Default Global Hotkeys"),
        default_hotkeys_desc: pick(
            "TT_DEFAULT_HOTKEYS_DESC",
            "Adjusts all visible monitors with compact overlay",
        ),
        sensor_poll_label: pick("TT_SENSOR_POLL_LABEL", "Poll"),
        mem_ui_label: pick("TT_MEM_UI_LABEL", "App interface"),
        mem_worker_label: pick("TT_MEM_WORKER_LABEL", "Monitor service"),
        mem_total_label: pick("TT_MEM_TOTAL_LABEL", "Total"),
        mem_ws_unit: pick("TT_MEM_ACTIVE_UNIT", "MB active"),
        mem_private_unit: pick("TT_MEM_PRIVATE_UNIT", "MB private"),
        worker_mock_label: pick("TT_WORKER_MOCK_LABEL", "fallback"),
        worker_connecting_label: pick("TT_WORKER_CONNECTING_LABEL", "offline"),
        generate_report_label: pick("SETTINGS_GENERAL_REPORT_TITLE", "Generate Report"),
        reenable_ddc_label: pick("TT_REENABLE_DDC_LABEL", "Re-enable DDC/CI"),
        dismiss_label: pick("GENERIC_DISMISS", "Dismiss"),
        language_label: pick("SETTINGS_GENERAL_LANGUAGE_TITLE", "Language"),
        language_system_label: pick("TT_LANGUAGE_SYSTEM", "System language"),
        confirm_reset_label: pick("TT_CONFIRM_RESET", "Confirm reset"),
        cancel_label: pick("GENERIC_CANCEL", "Cancel"),
        intro_title: pick("INTRO_TITLE", "Hello, Twinkle Tray!"),
        intro_instructions: pick(
            "INTRO_INSTRUCTIONS",
            "The tray icon for Twinkle Tray is probably hidden, so you should move it somewhere you can easily access it. See below for instructions.",
        ),
        intro_diagram_caption: pick(
            "TT_INTRO_DIAGRAM_CAPTION",
            "Click ^ in the taskbar, then drag the sun icon onto the taskbar.",
        ),
        intro_open_panel_label: pick("TT_INTRO_OPEN_PANEL", "Open Brightness Panel"),
        intro_got_it_label: pick("TT_INTRO_GOT_IT", "Got it"),
        no_compatible_displays: pick(
            "GENERIC_NO_COMPATIBLE_DISPLAYS",
            "No compatible displays found. Please check that \"DDC/CI\" is enabled for your displays.",
        ),
        empty_ddc_osd_hint: pick(
            "TT_EMPTY_DDC_OSD_HINT",
            "Open your monitor's on-screen menu (OSD) and enable DDC/CI, then click Retry.",
        ),
        empty_all_hidden: pick(
            "TT_EMPTY_ALL_HIDDEN",
            "All displays are hidden in Settings.",
        ),
        empty_open_settings_label: pick("TT_EMPTY_OPEN_SETTINGS", "Open Settings"),
        troubleshooting_link_label: pick(
            "TT_TROUBLESHOOTING_LINK",
            "DDC/CI Troubleshooting Guide",
        ),
        about_show_intro_label: pick("TT_ABOUT_SHOW_INTRO", "Show Intro Guide"),
        time_transition_label: pick("TT_TIME_TRANSITION_LABEL", "Transition"),
        speed_instant_label: pick("GENERIC_SPEED_INSTANT", "Instant"),
        speed_slow_label: pick("GENERIC_SPEED_SLOW", "Slow"),
        speed_medium_label: pick("GENERIC_SPEED_NORMAL", "Normal"),
        speed_fast_label: pick("GENERIC_SPEED_FAST", "Fast"),
        speed_very_fast_label: pick("GENERIC_SPEED_VERY_FAST", "Very fast"),
        time_animate_label: pick("SETTINGS_TIME_ANIMATE_TITLE", "Animate between times"),
        time_animate_hint: Cow::Borrowed("Smoothly blends brightness between scheduled rules"),
        time_startup_check_label: pick("SETTINGS_TIME_STARTUP_TITLE", "Check at app startup"),
        time_sensor_mode_label: pick("TT_TIME_SENSOR_MODE_LABEL", "Sensor Mode"),
        time_priority_hint: Cow::Borrowed("Choose how ambient light sensor and schedule combine"),
        time_priority_sensor_fallback_label: pick(
            "TT_TIME_PRIORITY_SENSOR_FALLBACK",
            "Sensor + Fallback",
        ),
        time_priority_schedule_first_label: pick(
            "TT_TIME_PRIORITY_SCHEDULE_FIRST",
            "Schedule First",
        ),
        time_priority_schedule_caps_label: pick(
            "TT_TIME_PRIORITY_SCHEDULE_CAPS",
            "Schedule Caps",
        ),
        time_wake_catchup_label: pick("TT_TIME_WAKE_CATCHUP_LABEL", "Wake Catch-up"),
        time_wake_window_label: Cow::Borrowed("Wake Window"),
        time_monitors_label: Cow::Borrowed("Monitors"),
        time_offset_label: Cow::Borrowed("Offset"),
        time_edit_label: Cow::Borrowed("Edit time"),
        sun_coords_edit_label: Cow::Borrowed("Edit solar coordinates"),
        sun_get_location_label: pick("SETTINGS_TIME_SUN_GET", "Get coordinates"),
        time_idle_title: pick("SETTINGS_TIME_IDLE_TITLE", "Idle Detection"),
        time_idle_enable_label: Cow::Borrowed("Dim displays when idle"),
        time_idle_timeout_label: Cow::Borrowed("Idle timeout"),
        time_idle_bright_label: Cow::Borrowed("Idle brightness"),
        time_idle_fs_label: pick(
            "SETTINGS_TIME_IDLE_FS_TITLE",
            "Fullscreen apps block idle detection",
        ),
        time_idle_media_label: pick(
            "SETTINGS_TIME_IDLE_MEDIA_TITLE",
            "Media blocks idle detection",
        ),
        time_pause_fs_label: Cow::Borrowed("Pause schedule in fullscreen"),
        hotkey_action_up_label: pick("TT_HOTKEY_ACTION_UP", "Brightness +"),
        hotkey_action_down_label: pick("TT_HOTKEY_ACTION_DOWN", "Brightness −"),
        hotkey_action_set_label: pick("TT_HOTKEY_ACTION_SET", "Set Level"),
        hotkey_action_cycle_label: pick("TT_HOTKEY_ACTION_CYCLE", "Cycle Presets"),
        hotkey_action_toggle_panel_label: pick("TT_HOTKEY_ACTION_TOGGLE_PANEL", "Toggle Panel"),
        hotkey_action_displays_off_label: pick("TT_HOTKEY_ACTION_DISPLAYS_OFF", "Displays Off"),
        hotkey_action_contrast_up_label: Cow::Borrowed("Contrast +"),
        hotkey_action_contrast_down_label: Cow::Borrowed("Contrast −"),
        hotkey_action_volume_up_label: Cow::Borrowed("Volume +"),
        hotkey_action_volume_down_label: Cow::Borrowed("Volume −"),
        hotkey_action_toggle_mute_label: Cow::Borrowed("Toggle Mute"),
        hotkey_action_set_input_label: Cow::Borrowed("Set Input"),
        hotkey_action_cycle_input_label: Cow::Borrowed("Cycle Input"),
        hotkey_action_set_vcp_label: Cow::Borrowed("Set VCP"),
        hotkey_vcp_edit_label: Cow::Borrowed("Edit VCP code & value"),
        active_monitor_label: Cow::Borrowed("Active Monitor"),
        hotkey_esc_cancel_label: pick("TT_HOTKEY_ESC_CANCEL", "Esc to cancel"),
        hotkey_press_keys_hint: pick("SETTINGS_HOTKEYS_PRESS_KEYS_HINT", "Press keys here"),
        hotkey_click_to_bind_label: pick("TT_HOTKEY_CLICK_TO_BIND", "Click to bind"),
        all_displays_label: pick("GENERIC_ALL_DISPLAYS", "All Displays"),
        sensor_err_unavailable: pick(
            "SETTINGS_LIGHT_SENSOR_WINDOWS_NOT_FOUND",
            "No Windows ambient light sensors found",
        ),
        sensor_err_permission_denied: pick(
            "TT_SENSOR_ERR_PERMISSION_DENIED",
            "Sensor access blocked by privacy settings",
        ),
        sensor_err_disconnected: pick(
            "TT_SENSOR_ERR_DISCONNECTED",
            "Ambient light sensor disconnected",
        ),
        sensor_err_invalid_reading: pick(
            "TT_SENSOR_ERR_INVALID_READING",
            "Sensor returned an invalid light reading",
        ),
        sensor_err_read_failed: pick(
            "TT_SENSOR_ERR_READ_FAILED",
            "Unable to read ambient light sensor",
        ),
        mute_label: pick("TT_MUTE_LABEL", "Mute"),
        monitor_fallback_label: pick("TT_MONITOR_LABEL", "Monitor"),
        move_up_label: pick("TT_MOVE_UP_LABEL", "Move up"),
        move_down_label: pick("TT_MOVE_DOWN_LABEL", "Move down"),
        vcp_code_label: pick("SETTINGS_FEATURES_ADD_VCP", "VCP Code"),
        time_rule_label: pick("TT_TIME_RULE_LABEL", "Time rule"),
        time_label: pick("TT_TIME_LABEL", "Time"),
        solar_trigger_label: pick("TT_SOLAR_TRIGGER_LABEL", "Solar trigger"),
        remove_time_label: pick("SETTINGS_TIME_REMOVE", "Remove time"),
        enabled_label: pick("TT_ENABLED_LABEL", "Enabled"),
        hotkey_label: pick("TT_HOTKEY_LABEL", "Hotkey"),
        hotkey_action_label: pick("SETTINGS_HOTKEY_ACTION", "Action"),
        hotkey_target_label: pick("SETTINGS_HOTKEY_TARGET", "Action Target"),
        hotkey_preset_label: pick("SETTINGS_HOTKEY_VALUE", "Value"),
        hotkey_remove_label: pick("SETTINGS_HOTKEYS_REMOVE", "Remove hotkey"),
        overlay_title: pick("TT_OVERLAY_TITLE", "Brightness Overlay"),
        decrease_label: pick("TT_DECREASE_LABEL", "Decrease"),
        increase_label: pick("TT_INCREASE_LABEL", "Increase"),
        reset_confirm_prompt: pick(
            "TT_RESET_CONFIRM_PROMPT",
            "Reset all settings to defaults? Activate Confirm reset or Cancel.",
        ),
    }
}

fn build_tray_labels(catalog: &Catalog) -> TrayMenuLabels {
    let pick = |key: &str, fallback: &str| -> String {
        debug_assert!(
            UI_I18N_KEYS.contains(&key),
            "translation key {key} must be listed in UI_I18N_KEYS"
        );
        let s = catalog.t(key);
        if !s.is_empty() {
            s.to_string()
        } else {
            fallback.to_string()
        }
    };
    TrayMenuLabels {
        show_panel: pick("TT_TRAY_SHOW_PANEL", "Show Brightness Panel"),
        hide_panel: pick("TT_TRAY_HIDE_PANEL", "Hide Brightness Panel"),
        refresh: pick("GENERIC_REFRESH_DISPLAYS", "Refresh displays"),
        sleep_monitors: pick("PANEL_BUTTON_TURN_OFF_DISPLAYS", "Turn off displays"),
        settings: pick("SETTINGS_TITLE", "Settings"),
        quit: pick("GENERIC_QUIT", "Quit"),
    }
}

fn register_configured_hotkeys(
    hwnd: HWND,
    bindings: &[HotkeyBinding],
) -> (Vec<RegisteredHotkey>, Vec<HotkeyRegStatus>) {
    let mut registered = Vec::new();
    let mut statuses = Vec::with_capacity(bindings.len());
    let mut seen_combos: HashSet<(u32, u32)> = HashSet::new();
    let mut next_id = HOTKEY_BASE_ID;
    let mod_mask = HK_MOD_CONTROL | HK_MOD_ALT | HK_MOD_SHIFT | HK_MOD_WIN;

    for b in bindings {
        if !b.enabled {
            statuses.push(HotkeyRegStatus::Disabled);
            continue;
        }
        if b.accelerator.trim().is_empty() {
            statuses.push(HotkeyRegStatus::Unset);
            continue;
        }
        let Ok(combo) = parse_accelerator(&b.accelerator) else {
            statuses.push(HotkeyRegStatus::InvalidAccelerator);
            continue;
        };
        let norm_key = (combo.modifiers & mod_mask, combo.vk);
        if !seen_combos.insert(norm_key) {
            statuses.push(HotkeyRegStatus::Duplicate);
            continue;
        }
        let effective_combo = HotkeyCombo {
            modifiers: modifiers_for_action(combo.modifiers, &b.action),
            vk: combo.vk,
        };
        if register_hotkey(hwnd.0 as isize, next_id, effective_combo).is_ok() {
            registered.push(RegisteredHotkey {
                id: next_id,
                binding_id: b.id.clone(),
                action: b.action.clone(),
                target_monitor: b.target_monitor.clone(),
                brightness_value: b.brightness_value,
                cycle_presets: b.cycle_presets.clone(),
                vcp_code: b.vcp_code,
                vcp_value: b.vcp_value,
                input_code: b.input_code,
            });
            next_id += 1;
            statuses.push(HotkeyRegStatus::Registered);
        } else {
            statuses.push(HotkeyRegStatus::OsConflict);
        }
    }

    let (register_default_up, register_default_down) = default_hotkeys_to_register(bindings);
    if register_default_up {
        let up_mods = HOT_KEY_MODIFIERS(modifiers_for_action(
            (MOD_CONTROL | MOD_ALT).0,
            "brightness_up",
        ));
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::RegisterHotKey(
                hwnd,
                HOTKEY_UP_ID,
                up_mods,
                VK_UP.0 as u32,
            );
        }
        registered.push(RegisteredHotkey {
            id: HOTKEY_UP_ID,
            binding_id: "default_up".into(),
            action: "brightness_up".into(),
            target_monitor: None,
            brightness_value: 50,
            cycle_presets: Vec::new(),
            vcp_code: None,
            vcp_value: None,
            input_code: None,
        });
    }
    if register_default_down {
        let down_mods = HOT_KEY_MODIFIERS(modifiers_for_action(
            (MOD_CONTROL | MOD_ALT).0,
            "brightness_down",
        ));
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::RegisterHotKey(
                hwnd,
                HOTKEY_DOWN_ID,
                down_mods,
                VK_DOWN.0 as u32,
            );
        }
        registered.push(RegisteredHotkey {
            id: HOTKEY_DOWN_ID,
            binding_id: "default_down".into(),
            action: "brightness_down".into(),
            target_monitor: None,
            brightness_value: 50,
            cycle_presets: Vec::new(),
            vcp_code: None,
            vcp_value: None,
            input_code: None,
        });
    }

    (registered, statuses)
}

fn unregister_all_hotkeys(hwnd: HWND, registered: &mut Vec<RegisteredHotkey>) {
    for hk in registered.drain(..) {
        let _ = unregister_hotkey(hwnd.0 as isize, hk.id);
    }
}

/// Runs deferred Win32 window mutations **outside** any `RefMut<AppState>` guard so synchronous
/// `WM_SIZE` / `WM_PAINT` / `WM_ACTIVATE` re-entry cannot trigger `BorrowMutError`.
fn execute_actions(state: &RefCell<AppState>, actions: Vec<DeferredAction>) {
    for action in actions {
        match action {
            DeferredAction::ShowPanel { activate } => {
                let Some((hwnd, x, y, w, h, is_dark, bd, is_win11)) =
                    state.try_borrow_mut().ok().map(|mut s| {
                        let _ = s.ensure_res();
                        let (hwnd, x, y, w, h) = s.compute_panel_rect();
                        (
                            hwnd,
                            x,
                            y,
                            w,
                            h,
                            s.palette.is_dark,
                            s.effective_backdrop(),
                            s.is_win11,
                        )
                    })
                else {
                    continue;
                };
                unsafe {
                    apply_dwm_styling(hwnd, is_dark, bd, is_win11);
                    let flags = if activate {
                        SWP_SHOWWINDOW
                    } else {
                        SWP_SHOWWINDOW | SWP_NOACTIVATE
                    };
                    let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, flags);
                    if activate {
                        let _ = SetForegroundWindow(hwnd);
                    }
                }
                let a11y_ev = if let Ok(mut s) = state.try_borrow_mut() {
                    resize_rt(&mut s.panel_rt, hwnd);
                    s.clamp_panel_focus_state();
                    s.paint_panel();
                    s.sync_panel_a11y()
                } else {
                    None
                };
                if let Some(ev) = a11y_ev {
                    ev.raise();
                }
            }
            DeferredAction::ResizePanelIfVisible => {
                let visible = state
                    .try_borrow()
                    .ok()
                    .map(|s| unsafe { IsWindowVisible(s.panel_hwnd).as_bool() })
                    .unwrap_or(false);
                if visible {
                    execute_actions(state, vec![DeferredAction::ShowPanel { activate: false }]);
                }
            }
            DeferredAction::ResizeIntroIfVisible => {
                let params = state.try_borrow().ok().and_then(|s| {
                    if unsafe { IsWindowVisible(s.intro_hwnd).as_bool() } {
                        Some(s.compute_intro_rect())
                    } else {
                        None
                    }
                });
                if let Some((hwnd, x, y, w, h)) = params {
                    unsafe {
                        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
                    }
                    if let Ok(mut s) = state.try_borrow_mut() {
                        resize_rt(&mut s.intro_rt, hwnd);
                        s.render_intro();
                    }
                }
            }
            DeferredAction::ResizeOverlayIfVisible => {
                let visible = state
                    .try_borrow()
                    .ok()
                    .map(|s| unsafe { IsWindowVisible(s.overlay_hwnd).as_bool() })
                    .unwrap_or(false);
                if visible {
                    let params = state
                        .try_borrow()
                        .ok()
                        .and_then(|s| s.compute_overlay_rect());
                    if let Some((ov_hwnd, x, y, w, h, _timeout)) = params {
                        unsafe {
                            let _ = SetWindowPos(ov_hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE);
                        }
                        let a11y_ev = if let Ok(mut s) = state.try_borrow_mut() {
                            resize_rt(&mut s.overlay_rt, ov_hwnd);
                            s.paint_overlay();
                            s.sync_overlay_a11y()
                        } else {
                            None
                        };
                        if let Some(ev) = a11y_ev {
                            ev.raise();
                        }
                    } else {
                        execute_actions(state, vec![DeferredAction::HideOverlay]);
                    }
                }
            }
            DeferredAction::HidePanel => {
                let hwnd = match state.try_borrow() {
                    Ok(s) => s.panel_hwnd,
                    Err(_) => continue,
                };
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                if let Ok(mut s) = state.try_borrow_mut() {
                    s.panel_active_slider = None;
                    s.panel_pressed.cancel();
                    s.panel_tooltip_dismissed_for = None;
                    s.panel_rt.clear();
                    s.last_toggle_time = Instant::now();
                    s.release_graphics_if_idle();
                }
            }
            DeferredAction::ShowOverlay => {
                let params = state
                    .try_borrow()
                    .ok()
                    .and_then(|s| s.compute_overlay_rect());
                let Some((hwnd, x, y, w, h, timeout)) = params else {
                    if let Ok(mut s) = state.try_borrow_mut()
                        && unsafe { IsWindowVisible(s.overlay_hwnd).as_bool() }
                    {
                        unsafe {
                            let _ = KillTimer(s.overlay_hwnd, TIMER_OVERLAY_HIDE);
                            let _ = ShowWindow(s.overlay_hwnd, SW_HIDE);
                        }
                        s.overlay_rt.clear();
                    }
                    continue;
                };
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        HWND_TOPMOST,
                        x,
                        y,
                        w,
                        h,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    let _ = SetTimer(hwnd, TIMER_OVERLAY_HIDE, timeout, None);
                }
                let a11y_ev = if let Ok(mut s) = state.try_borrow_mut() {
                    resize_rt(&mut s.overlay_rt, hwnd);
                    s.paint_overlay();
                    s.sync_overlay_a11y()
                } else {
                    None
                };
                if let Some(ev) = a11y_ev {
                    ev.raise();
                }
            }
            DeferredAction::HideOverlay => {
                let hwnd = match state.try_borrow() {
                    Ok(s) => s.overlay_hwnd,
                    Err(_) => continue,
                };
                unsafe {
                    let _ = KillTimer(hwnd, TIMER_OVERLAY_HIDE);
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                if let Ok(mut s) = state.try_borrow_mut() {
                    s.overlay_rt.clear();
                    s.release_graphics_if_idle();
                }
            }
            DeferredAction::ShowSettings => {
                let Some((hwnd, is_dark, bd, is_win11, tab)) =
                    state.try_borrow_mut().ok().map(|mut s| {
                        if s.settings_tab == SettingsTab::About {
                            let _ = s.update_memory_stats();
                        }
                        let _ = s.ensure_res();
                        (
                            s.settings_hwnd,
                            s.palette.is_dark,
                            s.effective_backdrop(),
                            s.is_win11,
                            s.settings_tab,
                        )
                    })
                else {
                    continue;
                };
                unsafe {
                    apply_dwm_styling(hwnd, is_dark, bd, is_win11);
                    let _ = ShowWindow(hwnd, SW_SHOW);
                    let _ = SetForegroundWindow(hwnd);
                    if should_arm_memory_timer(true, tab) {
                        let _ = SetTimer(hwnd, TIMER_MEMORY_REFRESH, 1000, None);
                    } else {
                        let _ = KillTimer(hwnd, TIMER_MEMORY_REFRESH);
                    }
                }
                let a11y_ev = if let Ok(mut s) = state.try_borrow_mut() {
                    s.clamp_settings_focus_state();
                    s.paint_settings();
                    s.sync_settings_a11y()
                } else {
                    None
                };
                if let Some(ev) = a11y_ev {
                    ev.raise();
                }
            }
            DeferredAction::HideSettings => {
                let hwnd = match state.try_borrow() {
                    Ok(s) => s.settings_hwnd,
                    Err(_) => continue,
                };
                unsafe {
                    let _ = KillTimer(hwnd, TIMER_MEMORY_REFRESH);
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                if let Ok(mut s) = state.try_borrow_mut() {
                    s.settings_pressed.cancel();
                    if s.cancel_hotkey_capture() {
                        let panel_hwnd = s.panel_hwnd;
                        unregister_all_hotkeys(panel_hwnd, &mut s.registered_hotkeys);
                        let (registered, statuses) =
                            register_configured_hotkeys(panel_hwnd, &s.settings.hotkeys);
                        s.registered_hotkeys = registered;
                        s.hotkey_statuses = statuses;
                    }
                    s.settings_rt.clear();
                    s.release_graphics_if_idle();
                }
            }
            DeferredAction::ShowIntro => {
                let Some((hwnd, x, y, w, h, is_dark, bd, is_win11)) =
                    state.try_borrow_mut().ok().map(|mut s| {
                        let _ = s.ensure_res();
                        let (hwnd, x, y, w, h) = s.compute_intro_rect();
                        (
                            hwnd,
                            x,
                            y,
                            w,
                            h,
                            s.palette.is_dark,
                            s.effective_backdrop(),
                            s.is_win11,
                        )
                    })
                else {
                    continue;
                };
                unsafe {
                    apply_dwm_styling(hwnd, is_dark, bd, is_win11);
                    let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_SHOWWINDOW);
                    let _ = SetForegroundWindow(hwnd);
                }
                let a11y_ev = if let Ok(mut s) = state.try_borrow_mut() {
                    resize_rt(&mut s.intro_rt, hwnd);
                    s.paint_intro();
                    s.sync_intro_a11y()
                } else {
                    None
                };
                if let Some(ev) = a11y_ev {
                    ev.raise();
                }
            }
            DeferredAction::HideIntro => {
                let hwnd = match state.try_borrow() {
                    Ok(s) => s.intro_hwnd,
                    Err(_) => continue,
                };
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                if let Ok(mut s) = state.try_borrow_mut() {
                    s.intro_hover = IntroHit::None;
                    s.intro_pressed.cancel();
                    s.intro_focus = IntroHit::None;
                    s.intro_rt.clear();
                    s.release_graphics_if_idle();
                }
            }
            DeferredAction::RefreshDwmOnVisible => {
                let params = state.try_borrow().ok().map(|s| {
                    (
                        s.panel_hwnd,
                        s.settings_hwnd,
                        s.intro_hwnd,
                        s.palette.is_dark,
                        s.effective_backdrop(),
                        s.is_win11,
                    )
                });
                if let Some((panel_hwnd, settings_hwnd, intro_hwnd, is_dark, bd, is_win11)) = params
                {
                    unsafe {
                        if IsWindowVisible(panel_hwnd).as_bool() {
                            apply_dwm_styling(panel_hwnd, is_dark, bd, is_win11);
                        }
                        if IsWindowVisible(settings_hwnd).as_bool() {
                            apply_dwm_styling(settings_hwnd, is_dark, bd, is_win11);
                        }
                        if IsWindowVisible(intro_hwnd).as_bool() {
                            apply_dwm_styling(intro_hwnd, is_dark, bd, is_win11);
                        }
                    }
                }
            }
            DeferredAction::RenderPanel => {
                let a11y_ev = if let Ok(mut s) = state.try_borrow_mut() {
                    s.clamp_panel_focus_state();
                    s.paint_panel();
                    s.sync_panel_a11y()
                } else {
                    None
                };
                if let Some(ev) = a11y_ev {
                    ev.raise();
                }
            }
            DeferredAction::RenderSettings => {
                let a11y_ev = if let Ok(mut s) = state.try_borrow_mut() {
                    s.clamp_settings_focus_state();
                    s.paint_settings();
                    s.sync_settings_a11y()
                } else {
                    None
                };
                if let Some(ev) = a11y_ev {
                    ev.raise();
                }
            }
            DeferredAction::RenderIntro => {
                let a11y_ev = if let Ok(mut s) = state.try_borrow_mut() {
                    s.paint_intro();
                    s.sync_intro_a11y()
                } else {
                    None
                };
                if let Some(ev) = a11y_ev {
                    ev.raise();
                }
            }
            DeferredAction::RenderOverlay => {
                let a11y_ev = if let Ok(mut s) = state.try_borrow_mut() {
                    if unsafe { IsWindowVisible(s.overlay_hwnd).as_bool() } {
                        s.paint_overlay();
                        s.sync_overlay_a11y()
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(ev) = a11y_ev {
                    ev.raise();
                }
            }
            DeferredAction::ShowTrayMenu { panel_visible } => {
                if let Ok(s) = state.try_borrow()
                    && let Some(tray) = s.tray.as_ref()
                {
                    tray.show_context_menu(panel_visible, &s.tray_labels);
                }
            }
            DeferredAction::SyncAutomationTimer => {
                let mut followups = Vec::new();
                let params = state.try_borrow_mut().ok().map(|mut s| {
                    s.sync_media_monitor();
                    s.sync_light_sensor_worker();
                    followups = s.sync_idle_controller_config();
                    let base_sensor_ms =
                        effective_light_sensor_polling_ms(s.settings.light_sensor.polling_ms);
                    (
                        s.panel_hwnd,
                        s.has_active_schedule(),
                        s.has_active_light_sensor(),
                        s.has_active_idle(),
                        effective_light_sensor_backoff_ms(
                            base_sensor_ms,
                            s.light_sensor_error_backoff_level,
                        ),
                    )
                });
                if let Some((hwnd, schedule_active, sensor_active, idle_active, sensor_ms)) = params
                {
                    unsafe {
                        if schedule_active {
                            let _ = SetTimer(hwnd, TIMER_AUTOMATION, 30_000, None);
                        } else {
                            let _ = KillTimer(hwnd, TIMER_AUTOMATION);
                        }
                        if sensor_active {
                            let _ = SetTimer(hwnd, TIMER_LIGHT_SENSOR, sensor_ms, None);
                        } else {
                            let _ = KillTimer(hwnd, TIMER_LIGHT_SENSOR);
                        }
                        if idle_active {
                            let _ = SetTimer(hwnd, TIMER_IDLE, IDLE_POLL_INTERVAL_MS, None);
                        } else {
                            let _ = KillTimer(hwnd, TIMER_IDLE);
                        }
                    }
                }
                if !followups.is_empty() {
                    execute_actions(state, followups);
                }
            }
            DeferredAction::SyncWakeRetryTimer(delay_ms) => {
                let hwnd = state.try_borrow().ok().map(|s| s.panel_hwnd);
                if let Some(hwnd) = hwnd {
                    unsafe {
                        if let Some(ms) = delay_ms {
                            let _ = SetTimer(hwnd, TIMER_WAKE_RETRY, ms, None);
                        } else {
                            let _ = KillTimer(hwnd, TIMER_WAKE_RETRY);
                        }
                    }
                }
            }
            DeferredAction::SyncMemoryTimer => {
                let params = state
                    .try_borrow()
                    .ok()
                    .map(|s| (s.settings_hwnd, s.settings_tab));
                if let Some((hwnd, tab)) = params {
                    unsafe {
                        let visible = IsWindowVisible(hwnd).as_bool();
                        if should_arm_memory_timer(visible, tab) {
                            let _ = SetTimer(hwnd, TIMER_MEMORY_REFRESH, 1000, None);
                        } else {
                            let _ = KillTimer(hwnd, TIMER_MEMORY_REFRESH);
                        }
                    }
                }
            }
            DeferredAction::SyncTransitionTimer => {
                let params = state.try_borrow_mut().ok().map(|mut s| {
                    let desired = s
                        .active_transitions
                        .values()
                        .map(|(_, speed)| speed.step_interval_ms().max(15))
                        .min();
                    let changed = desired != s.transition_timer_interval_ms;
                    if changed {
                        s.transition_timer_interval_ms = desired;
                    }
                    (s.panel_hwnd, desired, changed)
                });
                if let Some((hwnd, desired, changed)) = params
                    && changed
                {
                    unsafe {
                        if let Some(ms) = desired {
                            let _ = SetTimer(hwnd, TIMER_TRANSITION, ms as u32, None);
                        } else {
                            let _ = KillTimer(hwnd, TIMER_TRANSITION);
                        }
                    }
                }
            }
            DeferredAction::SuspendHotkeys => {
                if let Ok(mut s) = state.try_borrow_mut() {
                    let hwnd = s.panel_hwnd;
                    unregister_all_hotkeys(hwnd, &mut s.registered_hotkeys);
                }
            }
            DeferredAction::ReregisterHotkeys => {
                if let Ok(mut s) = state.try_borrow_mut() {
                    let hwnd = s.panel_hwnd;
                    unregister_all_hotkeys(hwnd, &mut s.registered_hotkeys);
                    let (registered, statuses) =
                        register_configured_hotkeys(hwnd, &s.settings.hotkeys);
                    s.registered_hotkeys = registered;
                    s.hotkey_statuses = statuses;
                    s.settings_layout_cache.invalidate();
                    s.render_settings();
                }
            }
            DeferredAction::PromptMonitorRename { index } => {
                let info = state.try_borrow().ok().and_then(|s| {
                    let m = s.monitors.get(index)?;
                    let current = s
                        .settings
                        .custom_names
                        .get(&m.key)
                        .cloned()
                        .unwrap_or_else(|| m.name.clone());
                    Some((
                        s.modal_dialog_context(),
                        m.key.clone(),
                        current,
                        s.rename_dialog_strings.clone(),
                    ))
                });
                let Some((ctx, key, current, strings)) = info else {
                    continue;
                };
                if let Some(result) = prompt_rename_dialog(ctx, &current, &strings)
                    && let Ok(mut s) = state.try_borrow_mut()
                {
                    match result {
                        RenameResult::Set(name) => {
                            s.settings.custom_names.insert(key, name);
                        }
                        RenameResult::Reset => {
                            s.settings.custom_names.remove(&key);
                        }
                    }
                    s.save_settings();
                    s.render_settings();
                    s.render_panel();
                }
            }
            DeferredAction::PromptSolarCoords => {
                let info = state.try_borrow().ok().map(|s| {
                    (
                        s.modal_dialog_context(),
                        s.settings.suncalc_lat,
                        s.settings.suncalc_lon,
                        CoordsDialogStrings {
                            title: s.panel_strings.sun_coords_edit_label.to_string(),
                            get_location: s.panel_strings.sun_get_location_label.to_string(),
                            latitude: s.catalog.t("SETTINGS_TIME_LAT").to_string(),
                            longitude: s.catalog.t("SETTINGS_TIME_LONG").to_string(),
                            save: s.catalog.t("GENERIC_SAVE").to_string(),
                            cancel: s.panel_strings.cancel_label.to_string(),
                        },
                    )
                });
                let Some((ctx, lat, lon, strings)) = info else {
                    continue;
                };
                if let Some((new_lat, new_lon)) = prompt_coordinates_dialog(ctx, lat, lon, &strings)
                    && let Ok(mut s) = state.try_borrow_mut()
                {
                    s.settings.suncalc_lat = new_lat;
                    s.settings.suncalc_lon = new_lon;
                    s.sync_scheduler_config();
                    s.save_settings();
                    s.render_settings();
                }
            }
            DeferredAction::PromptTimeRuleTime { index } => {
                let info = state.try_borrow().ok().and_then(|s| {
                    let rule = s.settings.adjustment_times.get(index)?;
                    if rule.sun_event.is_some() {
                        return None;
                    }
                    Some((
                        s.modal_dialog_context(),
                        rule.time.clone(),
                        s.panel_strings.time_edit_label.to_string(),
                        s.catalog.t("GENERIC_SAVE").to_string(),
                        s.panel_strings.cancel_label.to_string(),
                    ))
                });
                let Some((ctx, current_time, title, save_lbl, cancel_lbl)) = info else {
                    continue;
                };
                if let Some(new_time) =
                    prompt_time_dialog(ctx, &current_time, &title, &save_lbl, &cancel_lbl)
                    && let Ok(mut s) = state.try_borrow_mut()
                    && let Some(rule) = s.settings.adjustment_times.get_mut(index)
                {
                    rule.time = new_time;
                    s.sync_scheduler_config();
                    s.save_settings();
                    s.render_settings();
                }
            }
            DeferredAction::PromptHotkeyVcp { index } => {
                let info = state.try_borrow().ok().and_then(|s| {
                    let hk = s.settings.hotkeys.get(index)?;
                    if hk.action != "set_vcp" {
                        return None;
                    }
                    Some((
                        s.modal_dialog_context(),
                        hk.vcp_code.unwrap_or(0x12),
                        hk.vcp_value.unwrap_or(50),
                        s.settings.allow_arbitrary_vcp,
                        VcpDialogStrings {
                            title: s.panel_strings.hotkey_vcp_edit_label.to_string(),
                            save: s.catalog.t("GENERIC_SAVE").to_string(),
                            cancel: s.panel_strings.cancel_label.to_string(),
                        },
                    ))
                });
                let Some((ctx, code, val, allow_arbitrary_vcp, strings)) = info else {
                    continue;
                };
                if let Some((new_code, new_val)) =
                    prompt_vcp_dialog(ctx, code, val, allow_arbitrary_vcp, &strings)
                {
                    let mut rereg = false;
                    if let Ok(mut s) = state.try_borrow_mut()
                        && let Some(hk) = s.settings.hotkeys.get_mut(index)
                    {
                        hk.vcp_code = Some(new_code);
                        hk.vcp_value = Some(new_val);
                        s.save_settings();
                        rereg = true;
                    }
                    if rereg {
                        execute_actions(
                            state,
                            vec![
                                DeferredAction::ReregisterHotkeys,
                                DeferredAction::RenderSettings,
                            ],
                        );
                    }
                }
            }
        }
    }
}

fn toggle_panel_action(state: &RefCell<AppState>) -> Vec<DeferredAction> {
    let (skip, hwnd) = match state.try_borrow() {
        Ok(s) => (
            s.last_toggle_time.elapsed() < Duration::from_millis(120),
            s.panel_hwnd,
        ),
        Err(_) => return Vec::new(),
    };
    if skip {
        return Vec::new();
    }
    let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
    if visible {
        vec![DeferredAction::HidePanel]
    } else {
        if let Ok(s) = state.try_borrow() {
            s.refresh_or_reconnect(s.settings.check_current_values);
        }
        vec![DeferredAction::ShowPanel { activate: true }]
    }
}

pub fn run_gui(opts: LaunchOptions) -> windows::core::Result<()> {
    unsafe {
        let hinstance: HINSTANCE = GetModuleHandleW(None)?.into();
        register_class(hinstance, PANEL_CLASS, panel_wnd_proc)?;
        register_class(hinstance, OVERLAY_CLASS, overlay_wnd_proc)?;
        register_class(hinstance, SETTINGS_CLASS, settings_wnd_proc)?;
        register_class(hinstance, INTRO_CLASS, intro_wnd_proc)?;

        let load_res = load_settings_checked(&default_settings_path());
        let settings_load_warning = load_res.warning_message();
        let settings_save_blocked = load_res.should_block_overwrite();
        if let Some(ref warn) = settings_load_warning {
            default_logger().warn("tt-app", warn);
        }
        let mut settings = load_res.settings;
        if opts.mock_mode {
            settings.use_mock_monitors = true;
        }
        if let Some(t) = opts.theme_override {
            settings.theme = t;
        }

        let catalog = Catalog::load_for_setting(&settings.language);
        let panel_strings = build_panel_strings(&catalog);
        let tray_labels = build_tray_labels(&catalog);
        let rename_dialog_strings = build_rename_dialog_strings(&catalog);
        let is_rtl = catalog.is_rtl();
        let text_scale = read_text_scale_factor();

        let is_win11 = is_windows_11();
        let accent_rgb = read_windows_accent_color();
        let palette = if is_high_contrast_active() {
            build_high_contrast_palette()
        } else {
            build_palette(resolve_is_dark(settings.theme), accent_rgb)
        };
        let storage_paths = StoragePaths::default_paths();
        let storage_label = format!(
            "{} ({})",
            storage_paths.base_dir.display(),
            if storage_paths.is_portable() {
                "portable"
            } else {
                "AppData"
            }
        );

        let show_intro = should_show_intro_on_startup(&settings, &opts);
        let initial_scheduler = TimeScheduler::new(build_scheduler_config(&settings));
        let initial_monitors = if opts.mock_mode {
            let mut m = MonitorInfo::mock_monitors();
            sort_monitors_for_settings(
                &mut m,
                settings.sort_by_windows_layout,
                &settings.display_order,
            );
            m
        } else {
            Vec::new()
        };
        let state = Rc::new(RefCell::new(AppState {
            res: None,
            settings,
            catalog,
            panel_strings,
            tray_labels,
            rename_dialog_strings,
            is_rtl,
            text_scale,
            is_win11,
            accent_rgb,
            palette,
            panel_hwnd: HWND::default(),
            overlay_hwnd: HWND::default(),
            settings_hwnd: HWND::default(),
            intro_hwnd: HWND::default(),
            panel_rt: RenderTargetSlot::default(),
            overlay_rt: RenderTargetSlot::default(),
            settings_rt: RenderTargetSlot::default(),
            intro_rt: RenderTargetSlot::default(),
            panel_layout_cache: PanelLayoutCache::new(),
            settings_layout_cache: SettingsLayoutCache::new(),
            panel_scroll_y: 0.0,
            panel_max_height_dip: None,
            language_dropdown_open: false,
            tray: None,
            tray_limiter: TrayRateLimiter::new(),
            taskbar_created_msg: 0,
            ipc: None,
            ipc_reaper: None,
            settings_writer: None,
            settings_save_rx: None,
            light_sensor_worker: None,
            light_sensor_error_backoff_level: 0,
            autolaunch_tx: None,
            autolaunch_rx: None,
            worker_status: if opts.mock_mode {
                WorkerStatus::Mock
            } else {
                WorkerStatus::Connecting
            },
            monitors: initial_monitors,
            expanded_features: HashSet::new(),
            expanded_time_rules: HashSet::new(),
            idle_controller: IdleDimmingController::new(),
            media_monitor: None,
            panel_hover: PanelHit::None,
            panel_pressed: PointerPressState::default(),
            panel_focus: PanelHit::None,
            panel_tooltip_dismissed_for: None,
            panel_active_slider: None,
            panel_tracking_mouse: false,
            last_ipc_send: Instant::now(),
            last_brightness_target: HashMap::new(),
            last_feature_target: HashMap::new(),
            confirmed_monitor_values: HashMap::new(),
            known_displays: load_known_displays(&storage_paths.known_displays_file()),
            known_displays_writer: None,
            pending_auto_apply: None,
            settings_tab: SettingsTab::General,
            settings_scroll_y: 0.0,
            settings_sidebar_scroll_y: 0.0,
            settings_hover: SettingsHit::None,
            settings_pressed: PointerPressState::default(),
            settings_focus: SettingsHit::None,
            settings_tracking_mouse: false,
            monitor_drag_source: None,
            monitor_drag_target: None,
            intro_hover: IntroHit::None,
            intro_pressed: PointerPressState::default(),
            intro_focus: IntroHit::None,
            intro_tracking_mouse: false,
            keyboard_focus_visible: false,
            pending_setting_refresh: SettingRefreshMask::NONE,
            a11y_panel: None,
            a11y_settings: None,
            a11y_overlay: None,
            a11y_intro: None,
            a11y_panel_map: HashMap::new(),
            a11y_settings_map: HashMap::new(),
            a11y_intro_map: HashMap::new(),
            a11y_action_queue: None,
            a11y_dirty: A11yDirtyFlags::default(),
            self_mem: current_process_memory(),
            worker_mem: None,
            current_lux: None,
            current_sensor_error: None,
            sensor_a11y_throttle: SensorA11yThrottle::default(),
            lux_smoother: LuxSmoother::new(SENSOR_SMOOTHING_WINDOW),
            last_sensor_target: HashMap::new(),
            manual_sensor_overrides: HashMap::new(),
            last_toggle_time: Instant::now() - Duration::from_secs(1),
            scheduler: initial_scheduler,
            startup_schedule_checked: false,
            pending_wake_catchup: None,
            active_transitions: HashMap::new(),
            transition_timer_interval_ms: None,
            registered_hotkeys: Vec::new(),
            hotkey_statuses: Vec::new(),
            hotkey_capture: None,
            hotkey_cycle_state: HotkeyCycleState::new(),
            pending_cli: opts.initial_cli,
            storage_paths,
            storage_label,
            update_status: UpdateStatus::Idle,
            update_rx: None,
            pipe_server: None,
            pipe_rx: None,
            udp_server: None,
            udp_rx: None,
            _power_guard: None,
            _session_guard: None,
            _device_guard: None,
            lifecycle: LifecycleState::new(),
            lid_closed: false,
            panel_banner: None,
            report_status: None,
            report_rx: None,
            settings_load_warning,
            settings_save_warning: None,
            autolaunch_warning: None,
            settings_save_blocked,
            reset_confirm_pending: false,
        }));

        let state_ptr_panel = Rc::into_raw(state.clone());
        let panel_hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            PANEL_CLASS,
            w!("Twinkle Tray"),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            356,
            240,
            None,
            None,
            hinstance,
            Some(state_ptr_panel.cast()),
        )?;

        let state_ptr_overlay = Rc::into_raw(state.clone());
        let overlay_hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            OVERLAY_CLASS,
            w!("Twinkle Tray Overlay"),
            WS_POPUP,
            0,
            0,
            216,
            80,
            None,
            None,
            hinstance,
            Some(state_ptr_overlay.cast()),
        )?;
        let _ = SetLayeredWindowAttributes(overlay_hwnd, COLORREF(0), 245, LWA_ALPHA);

        let settings_style = WS_OVERLAPPED
            | WS_CAPTION
            | WS_SYSMENU
            | WS_MINIMIZEBOX
            | WS_THICKFRAME
            | WS_MAXIMIZEBOX;
        let dpi = window_dpi(panel_hwnd);
        let scale = dpi / 96.0;
        let mut wr = RECT {
            left: 0,
            top: 0,
            right: (SETTINGS_WIDTH_DIP * scale).round() as i32,
            bottom: (SETTINGS_HEIGHT_DIP * scale).round() as i32,
        };
        let _ = AdjustWindowRectExForDpi(
            &mut wr,
            settings_style,
            false,
            Default::default(),
            dpi as u32,
        );
        let state_ptr_settings = Rc::into_raw(state.clone());
        let settings_hwnd = CreateWindowExW(
            Default::default(),
            SETTINGS_CLASS,
            w!("Twinkle Tray Settings"),
            settings_style,
            140,
            110,
            wr.right - wr.left,
            wr.bottom - wr.top,
            None,
            None,
            hinstance,
            Some(state_ptr_settings.cast()),
        )?;

        let intro_style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let (intro_w_dip, intro_h_dip) = intro_dimensions(text_scale);
        let mut intro_wr = RECT {
            left: 0,
            top: 0,
            right: (intro_w_dip * scale).round() as i32,
            bottom: (intro_h_dip * scale).round() as i32,
        };
        let _ = AdjustWindowRectExForDpi(
            &mut intro_wr,
            intro_style,
            false,
            Default::default(),
            dpi as u32,
        );
        let state_ptr_intro = Rc::into_raw(state.clone());
        let intro_hwnd = CreateWindowExW(
            Default::default(),
            INTRO_CLASS,
            w!("Twinkle Tray"),
            intro_style,
            160,
            120,
            intro_wr.right - intro_wr.left,
            intro_wr.bottom - intro_wr.top,
            None,
            None,
            hinstance,
            Some(state_ptr_intro.cast()),
        )?;

        {
            let mut s = state.borrow_mut();
            s.panel_hwnd = panel_hwnd;
            s.overlay_hwnd = overlay_hwnd;
            s.settings_hwnd = settings_hwnd;
            s.intro_hwnd = intro_hwnd;
            let panel_hwnd_raw = panel_hwnd.0 as isize;
            let a11y_queue = A11yActionQueue::new(panel_hwnd_raw, WM_APP_A11Y_ACTION);
            s.a11y_panel = Some(A11yAdapter::new(
                panel_hwnd,
                false,
                a11y_queue.handler(A11yWindowKind::Panel),
            ));
            s.a11y_overlay = Some(A11yAdapter::new(
                overlay_hwnd,
                false,
                a11y_queue.handler(A11yWindowKind::Overlay),
            ));
            s.a11y_settings = Some(A11yAdapter::new(
                settings_hwnd,
                false,
                a11y_queue.handler(A11yWindowKind::Settings),
            ));
            s.a11y_intro = Some(A11yAdapter::new(
                intro_hwnd,
                false,
                a11y_queue.handler(A11yWindowKind::Intro),
            ));
            s.a11y_action_queue = Some(a11y_queue);
            let (save_tx, save_rx) = mpsc::channel();
            s.settings_save_rx = Some(save_rx);
            s.settings_writer = Some(SettingsWriter::start(
                default_settings_path(),
                Duration::from_millis(250),
                Some(Box::new(move |res| {
                    let _ = save_tx.send(res);
                    post_app_message(panel_hwnd_raw, WM_APP_SETTINGS_SAVED);
                })),
            ));
            s.sync_light_sensor_worker();
            let (al_tx, al_rx) = mpsc::channel();
            s.autolaunch_tx = Some(al_tx);
            s.autolaunch_rx = Some(al_rx);
            s.spawn_autolaunch_reconcile();
            if s.has_active_light_sensor() {
                s.request_light_sensor_poll();
            }
            s.ipc_reaper = Some(start_ipc_reaper());
            s.taskbar_created_msg = RegisterWindowMessageW(w!("TaskbarCreated"));
            let initial_tip = s.panel_strings.title.to_string();
            s.tray = Some(TrayIcon::new(
                panel_hwnd,
                taskbar_uses_dark_theme(),
                &initial_tip,
            ));
            TASKBAR_SCROLL_MODE.store(s.settings.taskbar_scroll_mode.as_u8(), Ordering::Relaxed);
            s.refresh_tray_icon_rect();
            let initial_cfg = s.worker_config();
            s.ipc = Some(IpcClient::start(
                panel_hwnd,
                s.settings.use_mock_monitors,
                initial_cfg,
            ));
            let (registered, statuses) =
                register_configured_hotkeys(panel_hwnd, &s.settings.hotkeys);
            s.registered_hotkeys = registered;
            s.hotkey_statuses = statuses;
            if let Ok((srv, rx)) =
                NamedPipeServer::start_default(panel_hwnd.0 as isize, WM_APP_PIPE)
            {
                s.pipe_server = Some(srv);
                s.pipe_rx = Some(rx);
            }
            if (opts.udp_mode || s.settings.udp_enabled)
                && let Ok((udp, rx)) = UdpCommandServer::start_default_with_token(
                    s.settings.udp_port,
                    panel_hwnd.0 as isize,
                    WM_APP_UDP,
                    s.settings.udp_auth_token.clone(),
                )
            {
                s.udp_server = Some(udp);
                s.udp_rx = Some(rx);
            }
            s.known_displays_writer = Some(KnownDisplaysWriter::spawn(
                s.storage_paths.known_displays_file(),
                Duration::from_millis(400),
            ));
            if let Some(power_status) = query_power_status() {
                s.lifecycle.set_initial_power_source(power_status.source);
            }
            s._power_guard = PowerNotificationGuard::register(panel_hwnd).ok();
            s._session_guard = SessionNotificationGuard::register(panel_hwnd).ok();
            s._device_guard = DeviceNotificationGuard::register_monitor_interface(panel_hwnd).ok();
        }

        TASKBAR_RECT_CACHE.refresh();
        TASKBAR_WHEEL_TARGET_HWND.store(panel_hwnd.0 as isize, Ordering::Relaxed);
        let mouse_hook = MouseHookThread::start(hinstance);

        let mut startup_actions = vec![DeferredAction::SyncAutomationTimer];
        if opts.show_on_start {
            startup_actions.push(DeferredAction::ShowPanel { activate: true });
        }
        if opts.open_settings {
            startup_actions.push(DeferredAction::ShowSettings);
        }
        if show_intro {
            startup_actions.push(DeferredAction::ShowIntro);
        }
        execute_actions(&state, startup_actions);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Unhook the dedicated WH_MOUSE_LL thread FIRST so mouse input is never stalled
        // while we flush settings or join background workers on exit.
        TASKBAR_WHEEL_TARGET_HWND.store(0, Ordering::Relaxed);
        if let Some(hook_thread) = mouse_hook {
            hook_thread.stop();
        }
        if let Ok(mut s) = state.try_borrow_mut() {
            let _ = KillTimer(panel_hwnd, TIMER_SETTING_CHANGE);
            unregister_all_hotkeys(panel_hwnd, &mut s.registered_hotkeys);
            if let Some(mut pipe) = s.pipe_server.take() {
                pipe.shutdown();
            }
            s.pipe_rx = None;
            if let Some(mut udp) = s.udp_server.take() {
                udp.shutdown();
            }
            s.udp_rx = None;
            s._power_guard = None;
            s._session_guard = None;
            s._device_guard = None;
            if let Some(mut sensor) = s.light_sensor_worker.take() {
                sensor.shutdown();
            }
            if let Some(mut writer) = s.settings_writer.take() {
                writer.flush_and_shutdown();
            }
            if let Some(mut kd_writer) = s.known_displays_writer.take() {
                kd_writer.shutdown();
            }
            s.settings_save_rx = None;
            s.autolaunch_tx = None;
            s.autolaunch_rx = None;
            let idle_restore = s.idle_controller.take_restore_snapshot();
            if !idle_restore.is_empty() {
                let _ = s.restore_idle_brightness_snapshot(&idle_restore);
            }
            s.media_monitor = None;
            if let Some(ipc) = s.ipc.take() {
                ipc.shutdown();
            }
            if let Some(mut reaper) = s.ipc_reaper.take() {
                reaper.shutdown();
            }
            s.tray = None;
        }
        let _ = DestroyWindow(intro_hwnd);
        let _ = DestroyWindow(settings_hwnd);
        let _ = DestroyWindow(overlay_hwnd);
        let _ = DestroyWindow(panel_hwnd);

        Ok(())
    }
}

unsafe fn register_class(
    hinstance: HINSTANCE,
    name: PCWSTR,
    wnd_proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
) -> windows::core::Result<()> {
    unsafe {
        let app_icon = LoadIconW(hinstance, PCWSTR(std::ptr::without_provenance::<u16>(1)))
            .unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            hIcon: app_icon,
            hIconSm: app_icon,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: name,
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            return Err(windows::core::Error::from_win32());
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum DesktopWindow {
    Panel,
    Overlay,
    Settings,
    Intro,
}

unsafe fn arm_mouse_leave_tracking(hwnd: HWND, tracking: &mut bool) {
    unsafe {
        if !*tracking {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut tme);
            *tracking = true;
        }
    }
}

unsafe fn apply_dpi_suggested_rect(hwnd: HWND, lparam: LPARAM) {
    unsafe {
        if lparam.0 != 0 {
            let suggested = &*(lparam.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                None,
                suggested.left,
                suggested.top,
                suggested.right - suggested.left,
                suggested.bottom - suggested.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

unsafe fn dispatch_app_wnd_proc(
    window: DesktopWindow,
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    handle_msg: impl FnOnce(HWND, u32, WPARAM, LPARAM, &RefCell<AppState>) -> LRESULT,
) -> LRESULT {
    unsafe {
        if msg == WM_CREATE {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return LRESULT(0);
        }

        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<AppState>;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let state = &*ptr;

        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut ps);
                if let Ok(mut s) = state.try_borrow_mut() {
                    match window {
                        DesktopWindow::Panel => s.paint_panel(),
                        DesktopWindow::Overlay => s.paint_overlay(),
                        DesktopWindow::Settings => s.paint_settings(),
                        DesktopWindow::Intro => s.paint_intro(),
                    }
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_SIZE => {
                if let Ok(mut s) = state.try_borrow_mut() {
                    match window {
                        DesktopWindow::Panel => {
                            resize_rt(&mut s.panel_rt, hwnd);
                            s.request_panel_repaint();
                        }
                        DesktopWindow::Overlay => {
                            resize_rt(&mut s.overlay_rt, hwnd);
                            s.request_overlay_repaint();
                        }
                        DesktopWindow::Settings => {
                            resize_rt(&mut s.settings_rt, hwnd);
                            s.settings_layout_cache.invalidate();
                            s.request_settings_repaint();
                        }
                        DesktopWindow::Intro => {
                            resize_rt(&mut s.intro_rt, hwnd);
                            s.request_intro_repaint();
                        }
                    }
                }
                LRESULT(0)
            }
            WM_DPICHANGED => match window {
                DesktopWindow::Panel => {
                    if let Ok(mut s) = state.try_borrow_mut() {
                        s.panel_rt.clear();
                    }
                    execute_actions(state, vec![DeferredAction::ResizePanelIfVisible]);
                    LRESULT(0)
                }
                DesktopWindow::Settings => {
                    apply_dpi_suggested_rect(hwnd, lparam);
                    if let Ok(mut s) = state.try_borrow_mut() {
                        s.settings_rt.clear();
                        s.settings_layout_cache.invalidate();
                        s.render_settings();
                    }
                    LRESULT(0)
                }
                DesktopWindow::Intro => {
                    apply_dpi_suggested_rect(hwnd, lparam);
                    if let Ok(mut s) = state.try_borrow_mut() {
                        s.intro_rt.clear();
                        s.render_intro();
                    }
                    LRESULT(0)
                }
                DesktopWindow::Overlay => handle_msg(hwnd, msg, wparam, lparam, state),
            },
            WM_GETOBJECT => {
                let result = state.try_borrow_mut().ok().and_then(|mut s| {
                    let lang = bcp47_language_tag(s.catalog.code());
                    let notify = s.panel_hwnd.0 as isize;
                    let (root_id, title, kind, adapter) = match window {
                        DesktopWindow::Panel => (
                            PANEL_ROOT_ID,
                            s.panel_strings.title.to_string(),
                            A11yWindowKind::Panel,
                            s.a11y_panel.as_mut()?,
                        ),
                        DesktopWindow::Overlay => (
                            OVERLAY_ROOT_ID,
                            s.panel_strings.overlay_title.to_string(),
                            A11yWindowKind::Overlay,
                            s.a11y_overlay.as_mut()?,
                        ),
                        DesktopWindow::Settings => (
                            SETTINGS_ROOT_ID,
                            format!(
                                "{} — {}",
                                s.panel_strings.title, s.panel_strings.settings_tooltip
                            ),
                            A11yWindowKind::Settings,
                            s.a11y_settings.as_mut()?,
                        ),
                        DesktopWindow::Intro => (
                            INTRO_ROOT_ID,
                            s.panel_strings.intro_title.to_string(),
                            A11yWindowKind::Intro,
                            s.a11y_intro.as_mut()?,
                        ),
                    };
                    let mut handler = DeferredActivationHandler::new(
                        root_id,
                        title,
                        lang,
                        notify,
                        WM_APP_A11Y_REFRESH,
                        kind,
                    );
                    adapter.handle_wm_getobject(wparam, lparam, &mut handler)
                });
                if let Some(r) = result {
                    return r.into();
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_SETFOCUS => match window {
                DesktopWindow::Overlay => DefWindowProcW(hwnd, msg, wparam, lparam),
                DesktopWindow::Panel | DesktopWindow::Settings | DesktopWindow::Intro => {
                    let a11y_ev = state.try_borrow_mut().ok().and_then(|mut s| {
                        let adapter = match window {
                            DesktopWindow::Panel => s.a11y_panel.as_mut()?,
                            DesktopWindow::Settings => s.a11y_settings.as_mut()?,
                            DesktopWindow::Intro => s.a11y_intro.as_mut()?,
                            DesktopWindow::Overlay => return None,
                        };
                        adapter.update_window_focus_state(true)
                    });
                    if let Some(ev) = a11y_ev {
                        ev.raise();
                    }
                    LRESULT(0)
                }
            },
            WM_KILLFOCUS => match window {
                DesktopWindow::Overlay => DefWindowProcW(hwnd, msg, wparam, lparam),
                DesktopWindow::Settings => {
                    let (acts, a11y_ev) = state
                        .try_borrow_mut()
                        .ok()
                        .map(|mut s| {
                            if s.settings_pressed.cancel() {
                                s.invalidate_settings();
                            }
                            let acts = if s.cancel_hotkey_capture() {
                                vec![
                                    DeferredAction::ReregisterHotkeys,
                                    DeferredAction::RenderSettings,
                                ]
                            } else {
                                Vec::new()
                            };
                            let ev = s
                                .a11y_settings
                                .as_mut()
                                .and_then(|a| a.update_window_focus_state(false));
                            (acts, ev)
                        })
                        .unwrap_or_default();
                    if let Some(ev) = a11y_ev {
                        ev.raise();
                    }
                    execute_actions(state, acts);
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
                DesktopWindow::Panel | DesktopWindow::Intro => {
                    let a11y_ev = state.try_borrow_mut().ok().and_then(|mut s| {
                        match window {
                            DesktopWindow::Panel => {
                                if s.panel_pressed.cancel() {
                                    s.invalidate_panel();
                                }
                            }
                            DesktopWindow::Intro => {
                                if s.intro_pressed.cancel() {
                                    s.invalidate_intro();
                                }
                            }
                            DesktopWindow::Overlay | DesktopWindow::Settings => {}
                        }
                        let adapter = match window {
                            DesktopWindow::Panel => s.a11y_panel.as_mut()?,
                            DesktopWindow::Intro => s.a11y_intro.as_mut()?,
                            DesktopWindow::Overlay | DesktopWindow::Settings => return None,
                        };
                        adapter.update_window_focus_state(false)
                    });
                    if let Some(ev) = a11y_ev {
                        ev.raise();
                    }
                    LRESULT(0)
                }
            },
            WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => match window {
                DesktopWindow::Panel | DesktopWindow::Overlay => {
                    let area = decode_setting_change_area(msg, lparam);
                    let mask = classify_setting_broadcast(msg, wparam.0, area.as_deref());
                    if !mask.is_empty()
                        && let Ok(mut s) = state.try_borrow_mut()
                    {
                        s.pending_setting_refresh.merge(mask);
                        let target_hwnd = if s.panel_hwnd.0.is_null() {
                            hwnd
                        } else {
                            s.panel_hwnd
                        };
                        let _ = SetTimer(
                            target_hwnd,
                            TIMER_SETTING_CHANGE,
                            SETTING_CHANGE_COALESCE_MS,
                            None,
                        );
                    }
                    LRESULT(0)
                }
                DesktopWindow::Settings | DesktopWindow::Intro => {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            },
            WM_SETCURSOR => {
                if !matches!(window, DesktopWindow::Overlay)
                    && (lparam.0 & 0xFFFF) as u32 == HTCLIENT
                {
                    let cursor_kind = state.try_borrow().ok().and_then(|s| match window {
                        DesktopWindow::Panel => {
                            matches!(s.panel_hover, PanelHit::TroubleshootingLink)
                                .then_some(IDC_HAND)
                        }
                        DesktopWindow::Settings => {
                            if s.monitor_drag_source.is_some()
                                || matches!(s.settings_hover, SettingsHit::MonitorDragHandle(_))
                            {
                                Some(IDC_SIZEALL)
                            } else if matches!(
                                s.settings_hover,
                                SettingsHit::AboutGitHubLink
                                    | SettingsHit::AboutTroubleshootingLink
                                    | SettingsHit::MonitorsTroubleshootingLink
                            ) {
                                Some(IDC_HAND)
                            } else {
                                None
                            }
                        }
                        DesktopWindow::Intro => {
                            (s.intro_hover != IntroHit::None).then_some(IDC_HAND)
                        }
                        DesktopWindow::Overlay => None,
                    });
                    if let Some(cursor_id) = cursor_kind
                        && let Ok(cur) = LoadCursorW(None, cursor_id)
                    {
                        SetCursor(cur);
                        return LRESULT(1);
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_DESTROY => {
                if let Ok(mut s) = state.try_borrow_mut() {
                    match window {
                        DesktopWindow::Panel => s.a11y_panel = None,
                        DesktopWindow::Overlay => s.a11y_overlay = None,
                        DesktopWindow::Settings => s.a11y_settings = None,
                        DesktopWindow::Intro => s.a11y_intro = None,
                    }
                }
                let _ = Rc::from_raw(ptr);
                LRESULT(0)
            }
            _ => handle_msg(hwnd, msg, wparam, lparam, state),
        }
    }
}

unsafe extern "system" fn panel_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        dispatch_app_wnd_proc(
            DesktopWindow::Panel,
            hwnd,
            msg,
            wparam,
            lparam,
            |hwnd, msg, wparam, lparam, state| match msg {
                WM_ACTIVATE => {
                    if (wparam.0 & 0xFFFF) == WA_INACTIVE as usize {
                        execute_actions(state, vec![DeferredAction::HidePanel]);
                    }
                    LRESULT(0)
                }
                WM_KEYDOWN => {
                    let vk = wparam.0 as u16;
                    let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
                    let (handled, actions) = if let Ok(mut s) = state.try_borrow_mut() {
                        if vk == VK_ESCAPE.0 {
                            // Two-step Escape: dismiss active footer tooltip first, hide panel only when none is visible.
                            let active_tip = resolve_active_footer_tooltip(
                                &s.panel_hover,
                                &s.panel_focus,
                                s.keyboard_focus_visible,
                                s.panel_tooltip_dismissed_for.as_ref(),
                                &s.panel_strings,
                            )
                            .map(|(target, _)| target);
                            if let Some(target) = active_tip {
                                s.panel_tooltip_dismissed_for = Some(target);
                                (true, vec![DeferredAction::RenderPanel])
                            } else {
                                (true, vec![DeferredAction::HidePanel])
                            }
                        } else if vk == VK_TAB.0 {
                            let order = {
                                let (layout, _) = s.panel_layout_cached();
                                layout.focus_order()
                            };
                            let cur_idx = order.iter().position(|(h, _)| *h == s.panel_focus);
                            if let Some(next_idx) = step_focus_index(order.len(), cur_idx, shift) {
                                s.panel_focus = order[next_idx].0.clone();
                                s.keyboard_focus_visible = true;
                                s.panel_tooltip_dismissed_for = None;
                                s.scroll_panel_focus_into_view();
                            }
                            (true, vec![DeferredAction::RenderPanel])
                        } else if vk == VK_RETURN.0 || vk == VK_SPACE.0 {
                            s.keyboard_focus_visible = true;
                            let hit = s.panel_focus.clone();
                            if hit != PanelHit::None {
                                let acts = s.activate_panel_hit(&hit);
                                (true, acts)
                            } else {
                                (false, Vec::new())
                            }
                        } else if let Some((mon_id, kind)) = s
                            .panel_focus
                            .slider_info()
                            .map(|(id, k)| (id.to_string(), k))
                        {
                            let small_step = s.settings.scroll_amount.max(1) as i32;
                            let handled_slider =
                                if let Some(delta) = slider_arrow_delta(vk, small_step, s.is_rtl) {
                                    s.step_slider_by(&mon_id, kind, delta);
                                    true
                                } else {
                                    match vk {
                                        v if v == VK_PRIOR.0 => {
                                            s.step_slider_by(&mon_id, kind, 10);
                                            true
                                        }
                                        v if v == VK_NEXT.0 => {
                                            s.step_slider_by(&mon_id, kind, -10);
                                            true
                                        }
                                        v if v == VK_HOME.0 => {
                                            s.apply_slider_change(&mon_id, kind, 0, true);
                                            true
                                        }
                                        v if v == VK_END.0 => {
                                            s.apply_slider_change(&mon_id, kind, 100, true);
                                            true
                                        }
                                        _ => false,
                                    }
                                };
                            if handled_slider {
                                let was_focus_visible = s.keyboard_focus_visible;
                                s.keyboard_focus_visible = true;
                                s.clamp_panel_focus_state();
                                if !was_focus_visible {
                                    s.invalidate_panel();
                                }
                                (true, panel_slider_keydown_actions(true))
                            } else {
                                (false, Vec::new())
                            }
                        } else {
                            (false, Vec::new())
                        }
                    } else {
                        (false, Vec::new())
                    };
                    if !actions.is_empty() {
                        execute_actions(state, actions);
                    }
                    if handled {
                        return LRESULT(0);
                    }
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
                WM_COPYDATA => {
                    #[repr(C)]
                    struct CopyDataStruct {
                        dw_data: usize,
                        cb_data: u32,
                        lp_data: *const u8,
                    }
                    if lparam.0 != 0 {
                        let cds = &*(lparam.0 as *const CopyDataStruct);
                        if let Some(cli) =
                            decode_copydata(cds.dw_data, cds.lp_data, cds.cb_data as usize)
                        {
                            let acts = state
                                .try_borrow_mut()
                                .ok()
                                .and_then(|mut s| s.apply_cli_command(&cli).ok())
                                .unwrap_or_default();
                            execute_actions(state, acts);
                            return LRESULT(1);
                        }
                    }
                    LRESULT(0)
                }
                WM_MOUSEMOVE => {
                    let (x, y) = mouse_dip(hwnd, lparam);
                    if let Ok(mut s) = state.try_borrow_mut() {
                        arm_mouse_leave_tracking(hwnd, &mut s.panel_tracking_mouse);
                        if let Some((monitor_id, kind)) = s.panel_active_slider.clone() {
                            let slider_opt = {
                                let (layout, _) = s.panel_layout_cached();
                                layout.row_by_id(&monitor_id).map(|row| match kind {
                                    SliderKind::Brightness => Some(row.brightness_slider),
                                    SliderKind::Contrast => row.contrast_slider,
                                    SliderKind::Volume => row.volume_slider,
                                    SliderKind::Sdr => row.sdr_slider,
                                })
                            };
                            if let Some(rect_opt) = slider_opt {
                                if let Some(sr) = rect_opt {
                                    let val = sr.value_from_x(x);
                                    s.apply_slider_change(&monitor_id, kind, val, false);
                                }
                            } else {
                                // Target monitor disconnected or was hidden mid-drag: end cleanly.
                                s.panel_active_slider = None;
                                let _ = ReleaseCapture();
                                s.invalidate_panel();
                            }
                        } else if s.panel_pressed.is_armed() {
                            let hit = {
                                let (layout, _) = s.panel_layout_cached();
                                layout.hit_test(x, y)
                            };
                            let press_changed = s.panel_pressed.update_hover(&hit);
                            let hover_changed = hit != s.panel_hover;
                            if hover_changed {
                                s.panel_hover = hit;
                                s.panel_tooltip_dismissed_for = None;
                            }
                            if press_changed || hover_changed {
                                s.invalidate_panel();
                            }
                        } else {
                            let prev_hover = s.panel_hover.clone();
                            let raw_hit = {
                                let (layout, _) = s.panel_layout_cached();
                                layout.hit_test(x, y)
                            };
                            // Retain hover over an active footer tooltip or its 5 DIP vertical bridge
                            // unless pointer moved directly onto another footer button.
                            let hit = if !raw_hit.is_footer_button()
                                && prev_hover.is_footer_button()
                            {
                                let tip_text = footer_tooltip_text(&prev_hover, &s.panel_strings)
                                    .map(str::to_string);
                                let keep = tip_text.as_deref().is_some_and(|text| {
                                    s.panel_tooltip_dismissed_for.as_ref() != Some(&prev_hover) && {
                                        let (layout, _) = s.panel_layout_cached();
                                        layout.hit_test_footer_tooltip_zone(&prev_hover, text, x, y)
                                    }
                                });
                                if keep {
                                    prev_hover.clone()
                                } else {
                                    raw_hit
                                }
                            } else {
                                raw_hit
                            };
                            if hit != s.panel_hover {
                                s.panel_hover = hit;
                                s.panel_tooltip_dismissed_for = None;
                                s.invalidate_panel();
                            }
                        }
                    }
                    LRESULT(0)
                }
                WM_MOUSELEAVE => {
                    if let Ok(mut s) = state.try_borrow_mut() {
                        s.panel_tracking_mouse = false;
                        s.panel_tooltip_dismissed_for = None;
                        if s.panel_active_slider.is_none()
                            && !s.panel_pressed.is_armed()
                            && s.panel_hover != PanelHit::None
                        {
                            s.panel_hover = PanelHit::None;
                            s.invalidate_panel();
                        }
                    }
                    LRESULT(0)
                }
                WM_LBUTTONDOWN => {
                    let (x, y) = mouse_dip(hwnd, lparam);
                    if let Ok(mut s) = state.try_borrow_mut() {
                        s.keyboard_focus_visible = false;
                        let (hit, slider_val) = {
                            let (layout, _) = s.panel_layout_cached();
                            let hit = layout.hit_test(x, y);
                            let slider_val = match &hit {
                                PanelHit::BrightnessSlider(id) => layout
                                    .row_by_id(id)
                                    .map(|row| row.brightness_slider.value_from_x(x)),
                                PanelHit::ContrastSlider(id) => {
                                    layout.row_by_id(id).and_then(|row| {
                                        row.contrast_slider.map(|cs| cs.value_from_x(x))
                                    })
                                }
                                PanelHit::VolumeSlider(id) => layout
                                    .row_by_id(id)
                                    .and_then(|row| row.volume_slider.map(|vs| vs.value_from_x(x))),
                                PanelHit::SdrSlider(id) => layout
                                    .row_by_id(id)
                                    .and_then(|row| row.sdr_slider.map(|ss| ss.value_from_x(x))),
                                _ => None,
                            };
                            (hit, slider_val)
                        };
                        if hit != PanelHit::None {
                            s.panel_focus = hit.clone();
                        }
                        match &hit {
                            PanelHit::BrightnessSlider(monitor_id) => {
                                if let Some(val) = slider_val {
                                    s.panel_pressed.cancel();
                                    s.panel_active_slider =
                                        Some((monitor_id.clone(), SliderKind::Brightness));
                                    let _ = SetCapture(hwnd);
                                    s.apply_slider_change(
                                        monitor_id,
                                        SliderKind::Brightness,
                                        val,
                                        true,
                                    );
                                }
                            }
                            PanelHit::ContrastSlider(monitor_id) => {
                                if let Some(val) = slider_val {
                                    s.panel_pressed.cancel();
                                    s.panel_active_slider =
                                        Some((monitor_id.clone(), SliderKind::Contrast));
                                    let _ = SetCapture(hwnd);
                                    s.apply_slider_change(
                                        monitor_id,
                                        SliderKind::Contrast,
                                        val,
                                        true,
                                    );
                                }
                            }
                            PanelHit::VolumeSlider(monitor_id) => {
                                if let Some(val) = slider_val {
                                    s.panel_pressed.cancel();
                                    s.panel_active_slider =
                                        Some((monitor_id.clone(), SliderKind::Volume));
                                    let _ = SetCapture(hwnd);
                                    s.apply_slider_change(
                                        monitor_id,
                                        SliderKind::Volume,
                                        val,
                                        true,
                                    );
                                }
                            }
                            PanelHit::SdrSlider(monitor_id) => {
                                if let Some(val) = slider_val {
                                    s.panel_pressed.cancel();
                                    s.panel_active_slider =
                                        Some((monitor_id.clone(), SliderKind::Sdr));
                                    let _ = SetCapture(hwnd);
                                    s.apply_slider_change(monitor_id, SliderKind::Sdr, val, true);
                                }
                            }
                            PanelHit::None => {
                                if s.panel_pressed.cancel() {
                                    s.invalidate_panel();
                                }
                            }
                            _ => {
                                s.panel_active_slider = None;
                                s.panel_hover = hit.clone();
                                s.panel_pressed.arm(hit);
                                let _ = SetCapture(hwnd);
                                s.invalidate_panel();
                            }
                        }
                    }
                    LRESULT(0)
                }
                WM_LBUTTONUP => {
                    let (x, y) = mouse_dip(hwnd, lparam);
                    let actions = if let Ok(mut s) = state.try_borrow_mut() {
                        if let Some((monitor_id, kind)) = s.panel_active_slider.take() {
                            let _ = ReleaseCapture();
                            if let Some(mon_idx) = s.monitor_index_by_id(&monitor_id) {
                                let current_val = s.monitors.get(mon_idx).map(|m| match kind {
                                    SliderKind::Brightness => effective_level(m, &s.settings),
                                    SliderKind::Contrast => m.contrast,
                                    SliderKind::Volume => m.volume,
                                    SliderKind::Sdr => m
                                        .sdr_white_level_nits
                                        .map(tt_core::sdr_nits_to_percent)
                                        .unwrap_or(50),
                                });
                                if let Some(v) = current_val {
                                    s.apply_slider_change(&monitor_id, kind, v, true);
                                }
                            } else {
                                s.invalidate_panel();
                            }
                            Vec::new()
                        } else if s.panel_pressed.is_armed() {
                            let _ = ReleaseCapture();
                            let hit = {
                                let (layout, _) = s.panel_layout_cached();
                                layout.hit_test(x, y)
                            };
                            s.panel_hover = hit.clone();
                            if let Some(target) = s.panel_pressed.release(&hit) {
                                s.panel_focus = target.clone();
                                let acts = s.activate_panel_hit(&target);
                                if acts.is_empty() {
                                    s.invalidate_panel();
                                }
                                acts
                            } else {
                                s.invalidate_panel();
                                Vec::new()
                            }
                        } else {
                            Vec::new()
                        }
                    } else {
                        Vec::new()
                    };
                    if !actions.is_empty() {
                        execute_actions(state, actions);
                    }
                    LRESULT(0)
                }
                WM_CAPTURECHANGED => {
                    if let Ok(mut s) = state.try_borrow_mut() {
                        let had_slider = s.panel_active_slider.take().is_some();
                        let had_press = s.panel_pressed.cancel();
                        if had_slider || had_press {
                            s.invalidate_panel();
                        }
                    }
                    LRESULT(0)
                }
                WM_CANCELMODE => {
                    if let Ok(mut s) = state.try_borrow_mut() {
                        let had_slider = s.panel_active_slider.take().is_some();
                        let had_press = s.panel_pressed.cancel();
                        if had_slider || had_press {
                            let _ = ReleaseCapture();
                            s.invalidate_panel();
                        }
                    }
                    LRESULT(0)
                }
                WM_MOUSEWHEEL => {
                    let delta = ((wparam.0 >> 16) as i16) as i32;
                    if let Ok(mut s) = state.try_borrow_mut() {
                        let step =
                            if delta > 0 { 1 } else { -1 } * s.settings.scroll_amount.max(1) as i32;
                        let hover = s.panel_hover.clone();
                        match hover {
                            PanelHit::BrightnessSlider(monitor_id) => {
                                s.step_slider_by(&monitor_id, SliderKind::Brightness, step);
                            }
                            PanelHit::ContrastSlider(monitor_id) => {
                                s.step_slider_by(&monitor_id, SliderKind::Contrast, step);
                            }
                            PanelHit::VolumeSlider(monitor_id) => {
                                s.step_slider_by(&monitor_id, SliderKind::Volume, step);
                            }
                            PanelHit::SdrSlider(monitor_id) => {
                                s.step_slider_by(&monitor_id, SliderKind::Sdr, step);
                            }
                            _ => {
                                let max_scroll = s.panel_layout_cached().0.max_scroll;
                                if max_scroll > 0.0 {
                                    let scroll_step = if delta > 0 { -36.0 } else { 36.0 };
                                    let next =
                                        (s.panel_scroll_y + scroll_step).clamp(0.0, max_scroll);
                                    if (next - s.panel_scroll_y).abs() > 0.5 {
                                        s.panel_scroll_y = next;
                                        s.request_panel_repaint();
                                    }
                                }
                            }
                        }
                    }
                    LRESULT(0)
                }
                WM_APP_TRAY => {
                    let event = (lparam.0 & 0xFFFF) as u32;
                    match event {
                        WM_LBUTTONUP_MSG => {
                            let acts = toggle_panel_action(state);
                            execute_actions(state, acts);
                        }
                        WM_RBUTTONUP_MSG => {
                            let visible = IsWindowVisible(hwnd).as_bool();
                            execute_actions(
                                state,
                                vec![DeferredAction::ShowTrayMenu {
                                    panel_visible: visible,
                                }],
                            );
                        }
                        WM_MBUTTONUP_MSG => {
                            let action = state
                                .try_borrow()
                                .ok()
                                .map(|s| s.settings.tray_middle_click_action)
                                .unwrap_or(TrayMiddleClickAction::None);
                            match action {
                                TrayMiddleClickAction::None => {}
                                TrayMiddleClickAction::TogglePanel => {
                                    let acts = toggle_panel_action(state);
                                    execute_actions(state, acts);
                                }
                                TrayMiddleClickAction::SleepDisplays => {
                                    if let Ok(mut s) = state.try_borrow_mut() {
                                        s.sleep_all_displays();
                                    }
                                }
                                TrayMiddleClickAction::RefreshMonitors => {
                                    if let Ok(s) = state.try_borrow() {
                                        s.refresh_or_reconnect(true);
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                    LRESULT(0)
                }
                WM_COMMAND => {
                    let cmd = wparam.0 & 0xFFFF;
                    match cmd {
                        MENU_TOGGLE_PANEL => {
                            let acts = toggle_panel_action(state);
                            execute_actions(state, acts);
                        }
                        MENU_REFRESH => {
                            if let Ok(s) = state.try_borrow() {
                                s.refresh_or_reconnect(true);
                            }
                        }
                        MENU_SLEEP_MONITORS => {
                            if let Ok(mut s) = state.try_borrow_mut() {
                                s.sleep_all_displays();
                            }
                        }
                        MENU_SETTINGS => {
                            execute_actions(state, vec![DeferredAction::ShowSettings]);
                        }
                        MENU_QUIT => {
                            PostQuitMessage(0);
                        }
                        _ => {}
                    }
                    LRESULT(0)
                }
                WM_APP_IPC => {
                    let acts = state
                        .try_borrow_mut()
                        .ok()
                        .map(|mut s| s.drain_ipc())
                        .unwrap_or_default();
                    execute_actions(state, acts);
                    LRESULT(0)
                }
                WM_APP_UPDATE => {
                    let quit = state
                        .try_borrow_mut()
                        .ok()
                        .map(|mut s| s.drain_update_events())
                        .unwrap_or(false);
                    if quit {
                        PostQuitMessage(0);
                    } else {
                        execute_actions(state, vec![DeferredAction::RenderSettings]);
                    }
                    LRESULT(0)
                }
                WM_APP_REPORT => {
                    if let Ok(mut s) = state.try_borrow_mut() {
                        s.drain_report_events();
                    }
                    execute_actions(state, vec![DeferredAction::RenderSettings]);
                    LRESULT(0)
                }
                WM_APP_SETTINGS_SAVED => {
                    let changed = state
                        .try_borrow_mut()
                        .ok()
                        .map(|mut s| s.drain_settings_save_results())
                        .unwrap_or(false);
                    if changed {
                        execute_actions(state, vec![DeferredAction::RenderSettings]);
                    }
                    LRESULT(0)
                }
                WM_APP_LIGHT_SENSOR => {
                    let acts = state
                        .try_borrow_mut()
                        .ok()
                        .map(|mut s| s.drain_light_sensor_readings())
                        .unwrap_or_default();
                    execute_actions(state, acts);
                    LRESULT(0)
                }
                WM_APP_AUTOLAUNCH => {
                    let changed = state
                        .try_borrow_mut()
                        .ok()
                        .map(|mut s| s.drain_autolaunch_results())
                        .unwrap_or(false);
                    if changed {
                        execute_actions(state, vec![DeferredAction::RenderSettings]);
                    }
                    LRESULT(0)
                }
                WM_TIMER => {
                    if wparam.0 == TIMER_AUTOMATION {
                        let acts = state
                            .try_borrow_mut()
                            .ok()
                            .map(|mut s| s.run_automation_tick())
                            .unwrap_or_default();
                        execute_actions(state, acts);
                    } else if wparam.0 == TIMER_LIGHT_SENSOR {
                        if let Ok(s) = state.try_borrow()
                            && s.has_active_light_sensor()
                        {
                            s.request_light_sensor_poll();
                        }
                    } else if wparam.0 == TIMER_TRANSITION {
                        let acts = state
                            .try_borrow_mut()
                            .ok()
                            .map(|mut s| s.step_active_transitions())
                            .unwrap_or_default();
                        execute_actions(state, acts);
                    } else if wparam.0 == TIMER_TRAY_FLUSH {
                        if let Ok(mut s) = state.try_borrow_mut() {
                            s.flush_tray_update_on_timer();
                        }
                    } else if wparam.0 == TIMER_SLEEP_DISPLAYS {
                        let _ = KillTimer(hwnd, TIMER_SLEEP_DISPLAYS);
                        let _ = SendNotifyMessageW(
                            HWND_BROADCAST,
                            WM_SYSCOMMAND,
                            WPARAM(SC_MONITORPOWER as usize),
                            LPARAM(2),
                        );
                    } else if wparam.0 == TIMER_WAKE_RETRY {
                        let acts = state
                            .try_borrow_mut()
                            .ok()
                            .map(|mut s| s.handle_wake_retry_timer())
                            .unwrap_or_default();
                        execute_actions(state, acts);
                    } else if wparam.0 == TIMER_IDLE {
                        let acts = state
                            .try_borrow_mut()
                            .ok()
                            .map(|mut s| s.poll_idle_dimming())
                            .unwrap_or_default();
                        execute_actions(state, acts);
                    } else if wparam.0 == TIMER_SETTING_CHANGE {
                        let _ = KillTimer(hwnd, TIMER_SETTING_CHANGE);
                        let acts = state
                            .try_borrow_mut()
                            .ok()
                            .map(|mut s| {
                                let mask = s.pending_setting_refresh.take();
                                s.reload_system_metrics_and_theme_masked(mask)
                            })
                            .unwrap_or_default();
                        execute_actions(state, acts);
                    }
                    LRESULT(0)
                }
                WM_HOTKEY => {
                    let id = wparam.0 as i32;
                    let suppressed = state.try_borrow().ok().is_some_and(|s| {
                        s.lifecycle
                            .is_hotkey_suppressed(s.settings.disable_on_lock_screen)
                    });
                    if suppressed {
                        return LRESULT(0);
                    }
                    let matched = state
                        .try_borrow()
                        .ok()
                        .and_then(|s| s.registered_hotkeys.iter().find(|h| h.id == id).cloned());
                    let acts = match matched {
                        Some(ref hk) if hk.action == "toggle_panel" => toggle_panel_action(state),
                        Some(ref hk) => state
                            .try_borrow_mut()
                            .ok()
                            .map(|mut s| s.handle_hotkey_action(hk))
                            .unwrap_or_default(),
                        None => {
                            if id == HOTKEY_UP_ID {
                                state
                                    .try_borrow_mut()
                                    .ok()
                                    .map(|mut s| s.handle_hotkey_delta(1))
                                    .unwrap_or_default()
                            } else if id == HOTKEY_DOWN_ID {
                                state
                                    .try_borrow_mut()
                                    .ok()
                                    .map(|mut s| s.handle_hotkey_delta(-1))
                                    .unwrap_or_default()
                            } else {
                                Vec::new()
                            }
                        }
                    };
                    execute_actions(state, acts);
                    LRESULT(0)
                }
                WM_APP_PIPE => {
                    let acts = state
                        .try_borrow_mut()
                        .ok()
                        .map(|mut s| s.drain_pipe())
                        .unwrap_or_default();
                    execute_actions(state, acts);
                    LRESULT(0)
                }
                WM_APP_UDP => {
                    let acts = state
                        .try_borrow_mut()
                        .ok()
                        .map(|mut s| s.drain_udp())
                        .unwrap_or_default();
                    execute_actions(state, acts);
                    LRESULT(0)
                }
                WM_APP_TASKBAR_WHEEL => {
                    let delta = wparam.0 as isize as i32;
                    let acts = state
                        .try_borrow_mut()
                        .ok()
                        .map(|mut s| {
                            let step = compute_taskbar_wheel_step(
                                delta,
                                s.settings.scroll_amount,
                                s.settings.invert_scroll,
                            );
                            s.handle_delta_with_step(step)
                        })
                        .unwrap_or_default();
                    execute_actions(state, acts);
                    LRESULT(0)
                }
                WM_DISPLAYCHANGE => {
                    TASKBAR_RECT_CACHE.refresh();
                    let acts = state
                        .try_borrow_mut()
                        .ok()
                        .map(|mut s| {
                            s.refresh_tray_icon_rect();
                            s.handle_lifecycle_event(LifecycleEvent::DisplayChange)
                        })
                        .unwrap_or_default();
                    execute_actions(state, acts);
                    LRESULT(0)
                }
                WM_DEVICECHANGE => {
                    if let Some(dev_ev) = decode_device_change(wparam.0, lparam.0) {
                        let acts = state
                            .try_borrow_mut()
                            .ok()
                            .map(|mut s| s.handle_lifecycle_event(LifecycleEvent::Device(dev_ev)))
                            .unwrap_or_default();
                        execute_actions(state, acts);
                    }
                    LRESULT(1)
                }
                WM_WTSSESSION_CHANGE => {
                    if let Some(sess_ev) = decode_session_change(wparam.0) {
                        let acts = state
                            .try_borrow_mut()
                            .ok()
                            .map(|mut s| s.handle_lifecycle_event(LifecycleEvent::Session(sess_ev)))
                            .unwrap_or_default();
                        execute_actions(state, acts);
                    }
                    LRESULT(0)
                }
                WM_POWERBROADCAST => {
                    if let Some(ev) = decode_power_broadcast(wparam.0, lparam.0) {
                        match ev {
                            PowerEvent::LidStateChanged(lid_state) => {
                                let acts = state
                                    .try_borrow_mut()
                                    .ok()
                                    .map(|mut s| {
                                        let closed = lid_state == LidState::Closed;
                                        if s.lid_closed != closed {
                                            s.lid_closed = closed;
                                            s.sync_worker_config();
                                            s.update_tray_tooltip();
                                            if s.settings.hide_closed_lid {
                                                s.refresh_or_reconnect(false);
                                            }
                                            vec![DeferredAction::ResizePanelIfVisible]
                                        } else {
                                            Vec::new()
                                        }
                                    })
                                    .unwrap_or_default();
                                execute_actions(state, acts);
                            }
                            PowerEvent::ExternalBrightnessChanged(pct) => {
                                let acts = state
                                    .try_borrow_mut()
                                    .ok()
                                    .map(|mut s| s.handle_external_brightness_change(pct))
                                    .unwrap_or_default();
                                execute_actions(state, acts);
                            }
                            other => {
                                let acts = state
                                    .try_borrow_mut()
                                    .ok()
                                    .map(|mut s| {
                                        s.handle_lifecycle_event(LifecycleEvent::Power(other))
                                    })
                                    .unwrap_or_default();
                                execute_actions(state, acts);
                            }
                        }
                    }
                    LRESULT(1)
                }
                WM_APP_A11Y_ACTION => {
                    let acts = state
                        .try_borrow_mut()
                        .ok()
                        .map(|mut s| s.drain_a11y_actions())
                        .unwrap_or_default();
                    execute_actions(state, acts);
                    LRESULT(0)
                }
                WM_APP_A11Y_REFRESH => {
                    let a11y_ev = state.try_borrow_mut().ok().and_then(|mut s| {
                        let kind = A11yWindowKind::from_wparam(wparam)?;
                        if !should_run_a11y_refresh(&mut s.a11y_dirty, kind, lparam.0) {
                            return None;
                        }
                        match kind {
                            A11yWindowKind::Panel => s.sync_panel_a11y(),
                            A11yWindowKind::Overlay => s.sync_overlay_a11y(),
                            A11yWindowKind::Settings => s.sync_settings_a11y(),
                            A11yWindowKind::Intro => s.sync_intro_a11y(),
                        }
                    });
                    if let Some(ev) = a11y_ev {
                        ev.raise();
                    }
                    LRESULT(0)
                }
                _ => {
                    let is_taskbar_created = msg != 0
                        && state.try_borrow().ok().is_some_and(|s| {
                            s.taskbar_created_msg != 0 && msg == s.taskbar_created_msg
                        });
                    if is_taskbar_created {
                        TASKBAR_RECT_CACHE.refresh();
                        if let Ok(mut s) = state.try_borrow_mut() {
                            if let Some(tray) = s.tray.as_mut() {
                                tray.readd();
                                tray.update_theme(taskbar_uses_dark_theme());
                            }
                            s.refresh_tray_icon_rect();
                            s.update_tray_tooltip();
                        }
                        return LRESULT(0);
                    }
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            },
        )
    }
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        dispatch_app_wnd_proc(
            DesktopWindow::Overlay,
            hwnd,
            msg,
            wparam,
            lparam,
            |hwnd, msg, wparam, lparam, state| match msg {
                WM_DPICHANGED => {
                    if let Ok(mut s) = state.try_borrow_mut() {
                        s.overlay_rt.clear();
                    }
                    if IsWindowVisible(hwnd).as_bool() {
                        let params = state
                            .try_borrow()
                            .ok()
                            .and_then(|s| s.compute_overlay_rect());
                        if let Some((ov_hwnd, x, y, w, h, _timeout)) = params {
                            let _ = SetWindowPos(ov_hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE);
                            let a11y_ev = if let Ok(mut s) = state.try_borrow_mut() {
                                resize_rt(&mut s.overlay_rt, ov_hwnd);
                                s.paint_overlay();
                                s.sync_overlay_a11y()
                            } else {
                                None
                            };
                            if let Some(ev) = a11y_ev {
                                ev.raise();
                            }
                        } else {
                            execute_actions(state, vec![DeferredAction::HideOverlay]);
                        }
                    }
                    LRESULT(0)
                }
                WM_TIMER => {
                    if wparam.0 == TIMER_OVERLAY_HIDE {
                        execute_actions(state, vec![DeferredAction::HideOverlay]);
                    }
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            },
        )
    }
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        dispatch_app_wnd_proc(
            DesktopWindow::Settings,
            hwnd,
            msg,
            wparam,
            lparam,
            |hwnd, msg, wparam, lparam, state| match msg {
                WM_GETMINMAXINFO => {
                    if lparam.0 != 0 {
                        let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
                        let dpi = window_dpi(hwnd);
                        let scale = dpi / 96.0;
                        let style = WS_OVERLAPPED
                            | WS_CAPTION
                            | WS_SYSMENU
                            | WS_MINIMIZEBOX
                            | WS_THICKFRAME
                            | WS_MAXIMIZEBOX;
                        let mut rc = RECT {
                            left: 0,
                            top: 0,
                            right: (MIN_SETTINGS_WIDTH_DIP * scale).round() as i32,
                            bottom: (MIN_SETTINGS_HEIGHT_DIP * scale).round() as i32,
                        };
                        let _ = AdjustWindowRectExForDpi(
                            &mut rc,
                            style,
                            false,
                            Default::default(),
                            dpi as u32,
                        );
                        mmi.ptMinTrackSize.x = rc.right - rc.left;
                        mmi.ptMinTrackSize.y = rc.bottom - rc.top;
                    }
                    LRESULT(0)
                }
                WM_CLOSE => {
                    let mut acts = Vec::new();
                    if let Ok(mut s) = state.try_borrow_mut()
                        && s.cancel_hotkey_capture()
                    {
                        acts.push(DeferredAction::ReregisterHotkeys);
                    }
                    acts.push(DeferredAction::HideSettings);
                    execute_actions(state, acts);
                    LRESULT(0)
                }
                WM_ACTIVATE => {
                    if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                        let acts = state
                            .try_borrow_mut()
                            .ok()
                            .map(|mut s| {
                                if s.settings_pressed.cancel() {
                                    s.invalidate_settings();
                                }
                                if s.cancel_hotkey_capture() {
                                    vec![
                                        DeferredAction::ReregisterHotkeys,
                                        DeferredAction::RenderSettings,
                                    ]
                                } else {
                                    Vec::new()
                                }
                            })
                            .unwrap_or_default();
                        execute_actions(state, acts);
                    }
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
                WM_KEYDOWN | WM_SYSKEYDOWN => {
                    let is_capturing = state
                        .try_borrow()
                        .ok()
                        .is_some_and(|s| s.hotkey_capture.is_some());
                    if !is_capturing {
                        if msg != WM_KEYDOWN {
                            return DefWindowProcW(hwnd, msg, wparam, lparam);
                        }
                        let vk = wparam.0 as u32;
                        let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
                        if vk == VK_TAB.0 as u32 {
                            let handled = state.try_borrow_mut().ok().is_some_and(|mut s| {
                                let order = {
                                    let settings = s.settings.clone();
                                    s.settings_layout_cached().focus_order(&settings)
                                };
                                if order.is_empty() {
                                    return false;
                                }
                                let cur_idx =
                                    order.iter().position(|(h, _)| *h == s.settings_focus);
                                if let Some(next_idx) =
                                    step_focus_index(order.len(), cur_idx, shift)
                                {
                                    s.settings_focus = order[next_idx].0;
                                    s.keyboard_focus_visible = true;
                                    s.scroll_settings_focus_into_view();
                                    return true;
                                }
                                false
                            });
                            if handled {
                                execute_actions(state, vec![DeferredAction::RenderSettings]);
                                return LRESULT(0);
                            }
                            return DefWindowProcW(hwnd, msg, wparam, lparam);
                        }
                        if vk == VK_UP.0 as u32
                            || vk == VK_DOWN.0 as u32
                            || vk == VK_LEFT.0 as u32
                            || vk == VK_RIGHT.0 as u32
                            || vk == VK_HOME.0 as u32
                            || vk == VK_END.0 as u32
                        {
                            let (handled, acts) = state
                                .try_borrow_mut()
                                .ok()
                                .map(|mut s| {
                                    let canonical = canonical_settings_focus_hit(s.settings_focus);
                                    if let Some(plus_hit) = stepper_plus_for_minus(canonical)
                                        && let Some(action) =
                                            classify_stepper_key(vk, s.catalog.is_rtl())
                                    {
                                        s.keyboard_focus_visible = true;
                                        s.settings_focus = canonical;
                                        let acts = match action {
                                            StepperKeyAction::Increment => {
                                                activate_settings_hit(&mut s, plus_hit)
                                            }
                                            StepperKeyAction::Decrement => {
                                                activate_settings_hit(&mut s, canonical)
                                            }
                                            StepperKeyAction::Home => stepper_bounds_for_minus(
                                                canonical,
                                                &s.settings,
                                                &s.monitors,
                                                &s.panel_strings,
                                            )
                                            .map(|(min_v, _)| {
                                                apply_settings_spinbutton_value(
                                                    &mut s, canonical, min_v,
                                                )
                                            })
                                            .unwrap_or_default(),
                                            StepperKeyAction::End => stepper_bounds_for_minus(
                                                canonical,
                                                &s.settings,
                                                &s.monitors,
                                                &s.panel_strings,
                                            )
                                            .map(|(_, max_v)| {
                                                apply_settings_spinbutton_value(
                                                    &mut s, canonical, max_v,
                                                )
                                            })
                                            .unwrap_or_default(),
                                        };
                                        return (true, acts);
                                    }
                                    if s.settings_focus == SettingsHit::LanguageSelector
                                        && vk == VK_DOWN.0 as u32
                                    {
                                        s.language_dropdown_open = true;
                                        s.settings_layout_cache.invalidate();
                                        s.settings_focus = SettingsHit::LanguageOption(
                                            active_language_option_index(&s.settings),
                                        );
                                        s.keyboard_focus_visible = true;
                                        s.scroll_settings_focus_into_view();
                                        return (true, vec![DeferredAction::RenderSettings]);
                                    }
                                    if let SettingsHit::LanguageOption(cur_idx) = s.settings_focus
                                        && s.language_dropdown_open
                                        && let Some(next_idx) = step_language_option(
                                            cur_idx,
                                            tt_i18n::LANGUAGES.len() + 1,
                                            vk,
                                        )
                                    {
                                        s.settings_focus = SettingsHit::LanguageOption(next_idx);
                                        s.keyboard_focus_visible = true;
                                        s.scroll_settings_focus_into_view();
                                        return (true, vec![DeferredAction::RenderSettings]);
                                    }
                                    if vk == VK_UP.0 as u32 || vk == VK_DOWN.0 as u32 {
                                        let delta = if vk == VK_UP.0 as u32 { -1 } else { 1 };
                                        if let SettingsHit::Tab(cur_tab) = s.settings_focus {
                                            let cur_idx =
                                                SettingsTab::ALL.iter().position(|t| *t == cur_tab);
                                            if let Some(next_idx) = step_focus_index(
                                                SettingsTab::ALL.len(),
                                                cur_idx,
                                                delta < 0,
                                            ) {
                                                let next_tab = SettingsTab::ALL[next_idx];
                                                s.settings_focus = SettingsHit::Tab(next_tab);
                                                s.keyboard_focus_visible = true;
                                                return (
                                                    true,
                                                    activate_settings_hit(
                                                        &mut s,
                                                        SettingsHit::Tab(next_tab),
                                                    ),
                                                );
                                            }
                                        } else {
                                            let max_scroll = s.settings_layout_cached().max_scroll;
                                            if max_scroll > 0.0 {
                                                let step = if delta < 0 { -36.0 } else { 36.0 };
                                                let next = (s.settings_scroll_y + step)
                                                    .clamp(0.0, max_scroll);
                                                if (next - s.settings_scroll_y).abs() > 0.5 {
                                                    s.settings_scroll_y = next;
                                                    return (
                                                        true,
                                                        vec![DeferredAction::RenderSettings],
                                                    );
                                                }
                                            }
                                        }
                                    }
                                    (false, Vec::new())
                                })
                                .unwrap_or((false, Vec::new()));
                            if !acts.is_empty() {
                                execute_actions(state, acts);
                            }
                            if handled {
                                return LRESULT(0);
                            }
                            return DefWindowProcW(hwnd, msg, wparam, lparam);
                        }
                        if vk == VK_PRIOR.0 as u32 || vk == VK_NEXT.0 as u32 {
                            let step = if vk == VK_PRIOR.0 as u32 {
                                -180.0
                            } else {
                                180.0
                            };
                            let scrolled = state.try_borrow_mut().ok().is_some_and(|mut s| {
                                let max_scroll = s.settings_layout_cached().max_scroll;
                                if max_scroll > 0.0 {
                                    let next = (s.settings_scroll_y + step).clamp(0.0, max_scroll);
                                    if (next - s.settings_scroll_y).abs() > 0.5 {
                                        s.settings_scroll_y = next;
                                        return true;
                                    }
                                }
                                false
                            });
                            if scrolled {
                                execute_actions(state, vec![DeferredAction::RenderSettings]);
                            }
                            return LRESULT(0);
                        }
                        if vk == VK_RETURN.0 as u32 || vk == VK_SPACE.0 as u32 {
                            let acts = state
                                .try_borrow_mut()
                                .ok()
                                .map(|mut s| {
                                    let hit = s.settings_focus;
                                    if hit != SettingsHit::None {
                                        s.keyboard_focus_visible = true;
                                        activate_settings_hit(&mut s, hit)
                                    } else {
                                        Vec::new()
                                    }
                                })
                                .unwrap_or_default();
                            if !acts.is_empty() {
                                execute_actions(state, acts);
                                return LRESULT(0);
                            }
                            return LRESULT(0);
                        }
                        if vk == VK_ESCAPE.0 as u32 {
                            let acts = state
                                .try_borrow_mut()
                                .ok()
                                .map(|mut s| {
                                    if s.monitor_drag_source.take().is_some() {
                                        s.monitor_drag_target = None;
                                        let _ = ReleaseCapture();
                                        vec![DeferredAction::RenderSettings]
                                    } else if s.language_dropdown_open {
                                        s.language_dropdown_open = false;
                                        s.settings_focus = SettingsHit::LanguageSelector;
                                        s.settings_layout_cache.invalidate();
                                        s.scroll_settings_focus_into_view();
                                        vec![DeferredAction::RenderSettings]
                                    } else if s.reset_confirm_pending {
                                        s.reset_confirm_pending = false;
                                        s.clamp_settings_focus_state();
                                        vec![DeferredAction::RenderSettings]
                                    } else {
                                        vec![DeferredAction::HideSettings]
                                    }
                                })
                                .unwrap_or_default();
                            execute_actions(state, acts);
                            return LRESULT(0);
                        }
                        return DefWindowProcW(hwnd, msg, wparam, lparam);
                    }
                    let vk = wparam.0 as u32;
                    if vk == VK_ESCAPE.0 as u32 {
                        let acts = state
                            .try_borrow_mut()
                            .ok()
                            .map(|mut s| {
                                if s.cancel_hotkey_capture() {
                                    vec![
                                        DeferredAction::ReregisterHotkeys,
                                        DeferredAction::RenderSettings,
                                    ]
                                } else {
                                    Vec::new()
                                }
                            })
                            .unwrap_or_default();
                        execute_actions(state, acts);
                        return LRESULT(0);
                    }
                    if is_modifier_vk(vk) {
                        return LRESULT(0);
                    }
                    let mut modifiers = 0u32;
                    if (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 {
                        modifiers |= HK_MOD_CONTROL;
                    }
                    if (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 {
                        modifiers |= HK_MOD_ALT;
                    }
                    if (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 {
                        modifiers |= HK_MOD_SHIFT;
                    }
                    if (GetKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0
                        || (GetKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0
                    {
                        modifiers |= HK_MOD_WIN;
                    }
                    if let Some(accel) = format_accelerator(HotkeyCombo { modifiers, vk }) {
                        let acts = state
                            .try_borrow_mut()
                            .ok()
                            .map(|mut s| {
                                if s.commit_hotkey_capture(accel) {
                                    vec![
                                        DeferredAction::ReregisterHotkeys,
                                        DeferredAction::RenderSettings,
                                    ]
                                } else {
                                    Vec::new()
                                }
                            })
                            .unwrap_or_default();
                        execute_actions(state, acts);
                    }
                    LRESULT(0)
                }
                WM_TIMER => {
                    if wparam.0 == TIMER_MEMORY_REFRESH
                        && let Ok(mut s) = state.try_borrow_mut()
                    {
                        let visible = IsWindowVisible(hwnd).as_bool();
                        if !should_arm_memory_timer(visible, s.settings_tab) {
                            let _ = KillTimer(hwnd, TIMER_MEMORY_REFRESH);
                        } else if s.update_memory_stats() {
                            s.invalidate_settings();
                        }
                    }
                    LRESULT(0)
                }
                WM_MOUSEMOVE => {
                    let (x, y) = mouse_dip(hwnd, lparam);
                    if let Ok(mut s) = state.try_borrow_mut() {
                        arm_mouse_leave_tracking(hwnd, &mut s.settings_tracking_mouse);
                        if s.monitor_drag_source.is_some() {
                            let slot = s.settings_layout_cached().monitor_drag_insert_slot(y);
                            if s.monitor_drag_target != Some(slot) {
                                s.monitor_drag_target = Some(slot);
                                s.invalidate_settings();
                            }
                        } else if s.settings_pressed.is_armed() {
                            let hit = s.settings_layout_cached().hit_test(x, y);
                            let press_changed = s.settings_pressed.update_hover(&hit);
                            let hover_changed = hit != s.settings_hover;
                            if hover_changed {
                                s.settings_hover = hit;
                            }
                            if press_changed || hover_changed {
                                s.invalidate_settings();
                            }
                        } else {
                            let hit = s.settings_layout_cached().hit_test(x, y);
                            if hit != s.settings_hover {
                                s.settings_hover = hit;
                                s.invalidate_settings();
                            }
                        }
                    }
                    LRESULT(0)
                }
                WM_MOUSELEAVE => {
                    if let Ok(mut s) = state.try_borrow_mut() {
                        s.settings_tracking_mouse = false;
                        if s.monitor_drag_source.is_none()
                            && !s.settings_pressed.is_armed()
                            && s.settings_hover != SettingsHit::None
                        {
                            s.settings_hover = SettingsHit::None;
                            s.invalidate_settings();
                        }
                    }
                    LRESULT(0)
                }
                WM_MOUSEWHEEL => {
                    let delta = ((wparam.0 >> 16) as i16) as i32;
                    let mut pt = POINT::default();
                    let in_client =
                        GetCursorPos(&mut pt).is_ok() && ScreenToClient(hwnd, &mut pt).as_bool();
                    let scale = (window_dpi(hwnd) / 96.0).max(0.5);
                    let cx = pt.x as f32 / scale;
                    let cy = pt.y as f32 / scale;
                    if let Ok(mut s) = state.try_borrow_mut() {
                        let (in_sidebar, sb_max, max_scroll) = {
                            let layout = s.settings_layout_cached();
                            let over_sb = in_client
                                && cx >= layout.sidebar_rect.left
                                && cx <= layout.sidebar_rect.right
                                && cy >= layout.sidebar_rect.top
                                && cy <= layout.sidebar_rect.bottom;
                            (over_sb, layout.sidebar_max_scroll, layout.max_scroll)
                        };
                        let step = if delta > 0 { -36.0 } else { 36.0 };
                        if in_sidebar && sb_max > 0.0 {
                            let next = (s.settings_sidebar_scroll_y + step).clamp(0.0, sb_max);
                            if (next - s.settings_sidebar_scroll_y).abs() > 0.5 {
                                s.settings_sidebar_scroll_y = next;
                                s.request_settings_repaint();
                            }
                        } else if max_scroll > 0.0 {
                            let next = (s.settings_scroll_y + step).clamp(0.0, max_scroll);
                            if (next - s.settings_scroll_y).abs() > 0.5 {
                                s.settings_scroll_y = next;
                                s.request_settings_repaint();
                            }
                        }
                    }
                    LRESULT(0)
                }
                WM_LBUTTONDOWN => {
                    let (x, y) = mouse_dip(hwnd, lparam);
                    let acts = if let Ok(mut s) = state.try_borrow_mut() {
                        let (hit, card_idx) = {
                            let layout = s.settings_layout_cached();
                            (layout.hit_test(x, y), layout.monitor_card_index_at(x, y))
                        };
                        s.keyboard_focus_visible = false;
                        let drag_start = match hit {
                            SettingsHit::MonitorDragHandle(i) => Some(i),
                            SettingsHit::None if s.settings_tab == SettingsTab::Monitors => {
                                card_idx
                            }
                            _ => None,
                        };
                        if let Some(idx) = drag_start {
                            if idx < s.monitors.len() && s.monitors.len() > 1 {
                                s.settings_pressed.cancel();
                                s.monitor_drag_source = Some(idx);
                                s.monitor_drag_target = Some(idx);
                                SetCapture(hwnd);
                                vec![DeferredAction::RenderSettings]
                            } else {
                                Vec::new()
                            }
                        } else if hit != SettingsHit::None {
                            s.settings_focus = canonical_settings_focus_hit(hit);
                            s.settings_hover = hit;
                            s.settings_pressed.arm(hit);
                            SetCapture(hwnd);
                            s.invalidate_settings();
                            Vec::new()
                        } else {
                            if s.settings_pressed.cancel() {
                                s.invalidate_settings();
                            }
                            if s.cancel_hotkey_capture() {
                                vec![
                                    DeferredAction::ReregisterHotkeys,
                                    DeferredAction::RenderSettings,
                                ]
                            } else {
                                Vec::new()
                            }
                        }
                    } else {
                        Vec::new()
                    };
                    if !acts.is_empty() {
                        execute_actions(state, acts);
                    }
                    LRESULT(0)
                }
                WM_LBUTTONUP => {
                    let (x, y) = mouse_dip(hwnd, lparam);
                    let acts = if let Ok(mut s) = state.try_borrow_mut() {
                        if let Some(from) = s.monitor_drag_source.take() {
                            let _ = ReleaseCapture();
                            let slot = s.monitor_drag_target.take().unwrap_or(from);
                            let moved = drag_slot_to_target_index(s.monitors.len(), from, slot)
                                .is_some_and(|target| {
                                    move_monitor_to_index(&mut s.monitors, from, target)
                                });
                            if moved {
                                s.settings.sort_by_windows_layout = false;
                                s.settings.display_order =
                                    update_display_order_preserving_disconnected(
                                        &s.settings.display_order,
                                        &s.monitors,
                                    );
                                s.save_settings();
                                s.panel_layout_cache.invalidate();
                                s.settings_layout_cache.invalidate();
                                vec![
                                    DeferredAction::ResizePanelIfVisible,
                                    DeferredAction::RenderSettings,
                                ]
                            } else {
                                vec![DeferredAction::RenderSettings]
                            }
                        } else if s.settings_pressed.is_armed() {
                            let _ = ReleaseCapture();
                            let hit = s.settings_layout_cached().hit_test(x, y);
                            s.settings_hover = hit;
                            if let Some(target) = s.settings_pressed.release(&hit) {
                                s.settings_focus = canonical_settings_focus_hit(target);
                                let acts = activate_settings_hit(&mut s, target);
                                if acts.is_empty() {
                                    s.invalidate_settings();
                                }
                                acts
                            } else {
                                s.invalidate_settings();
                                Vec::new()
                            }
                        } else {
                            Vec::new()
                        }
                    } else {
                        Vec::new()
                    };
                    if !acts.is_empty() {
                        execute_actions(state, acts);
                    }
                    LRESULT(0)
                }
                WM_CAPTURECHANGED => {
                    if let Ok(mut s) = state.try_borrow_mut() {
                        let had_drag = s.monitor_drag_source.take().is_some();
                        if had_drag {
                            s.monitor_drag_target = None;
                        }
                        let had_press = s.settings_pressed.cancel();
                        if had_drag || had_press {
                            s.invalidate_settings();
                        }
                    }
                    LRESULT(0)
                }
                WM_CANCELMODE => {
                    if let Ok(mut s) = state.try_borrow_mut() {
                        let had_drag = s.monitor_drag_source.take().is_some();
                        if had_drag {
                            s.monitor_drag_target = None;
                        }
                        let had_press = s.settings_pressed.cancel();
                        if had_drag || had_press {
                            let _ = ReleaseCapture();
                            s.invalidate_settings();
                        }
                    }
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            },
        )
    }
}

unsafe extern "system" fn intro_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        dispatch_app_wnd_proc(
            DesktopWindow::Intro,
            hwnd,
            msg,
            wparam,
            lparam,
            |hwnd, msg, wparam, lparam, state| match msg {
                WM_CLOSE => {
                    let acts = state
                        .try_borrow_mut()
                        .ok()
                        .map(|mut s| s.dismiss_intro())
                        .unwrap_or_else(|| vec![DeferredAction::HideIntro]);
                    execute_actions(state, acts);
                    LRESULT(0)
                }
                WM_ACTIVATE => {
                    if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE
                        && let Ok(mut s) = state.try_borrow_mut()
                        && s.intro_pressed.cancel()
                    {
                        s.invalidate_intro();
                    }
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
                WM_MOUSEMOVE => {
                    let (x, y) = mouse_dip(hwnd, lparam);
                    if let Ok(mut s) = state.try_borrow_mut() {
                        arm_mouse_leave_tracking(hwnd, &mut s.intro_tracking_mouse);
                        let hit = s.intro_layout().hit_test(x, y);
                        if s.intro_pressed.is_armed() {
                            let press_changed = s.intro_pressed.update_hover(&hit);
                            let hover_changed = hit != s.intro_hover;
                            if hover_changed {
                                s.intro_hover = hit;
                            }
                            if press_changed || hover_changed {
                                s.invalidate_intro();
                            }
                        } else if hit != s.intro_hover {
                            s.intro_hover = hit;
                            s.invalidate_intro();
                        }
                    }
                    LRESULT(0)
                }
                WM_MOUSELEAVE => {
                    if let Ok(mut s) = state.try_borrow_mut() {
                        s.intro_tracking_mouse = false;
                        if !s.intro_pressed.is_armed() && s.intro_hover != IntroHit::None {
                            s.intro_hover = IntroHit::None;
                            s.invalidate_intro();
                        }
                    }
                    LRESULT(0)
                }
                WM_LBUTTONDOWN => {
                    let (x, y) = mouse_dip(hwnd, lparam);
                    if let Ok(mut s) = state.try_borrow_mut() {
                        let hit = s.intro_layout().hit_test(x, y);
                        s.keyboard_focus_visible = false;
                        if hit != IntroHit::None {
                            s.intro_focus = hit;
                            s.intro_hover = hit;
                            s.intro_pressed.arm(hit);
                            let _ = SetCapture(hwnd);
                            s.invalidate_intro();
                        } else if s.intro_pressed.cancel() {
                            s.invalidate_intro();
                        }
                    }
                    LRESULT(0)
                }
                WM_LBUTTONUP => {
                    let (x, y) = mouse_dip(hwnd, lparam);
                    let acts = state
                        .try_borrow_mut()
                        .ok()
                        .map(|mut s| {
                            if !s.intro_pressed.is_armed() {
                                return Vec::new();
                            }
                            let _ = ReleaseCapture();
                            let hit = s.intro_layout().hit_test(x, y);
                            s.intro_hover = hit;
                            s.keyboard_focus_visible = false;
                            if let Some(target) = s.intro_pressed.release(&hit) {
                                s.intro_focus = target;
                                let acts = s.activate_intro_hit(target);
                                if acts.is_empty() {
                                    s.invalidate_intro();
                                }
                                acts
                            } else {
                                s.invalidate_intro();
                                Vec::new()
                            }
                        })
                        .unwrap_or_default();
                    if !acts.is_empty() {
                        execute_actions(state, acts);
                    }
                    LRESULT(0)
                }
                WM_CAPTURECHANGED => {
                    if let Ok(mut s) = state.try_borrow_mut()
                        && s.intro_pressed.cancel()
                    {
                        s.invalidate_intro();
                    }
                    LRESULT(0)
                }
                WM_CANCELMODE => {
                    if let Ok(mut s) = state.try_borrow_mut()
                        && s.intro_pressed.cancel()
                    {
                        let _ = ReleaseCapture();
                        s.invalidate_intro();
                    }
                    LRESULT(0)
                }
                WM_KEYDOWN => {
                    let vk = wparam.0 as u16;
                    let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
                    let (handled, acts) = if let Ok(mut s) = state.try_borrow_mut() {
                        if vk == VK_ESCAPE.0 {
                            (true, s.dismiss_intro())
                        } else if vk == VK_TAB.0 {
                            let order = s.intro_layout().focus_order();
                            let cur_idx = order.iter().position(|(h, _)| *h == s.intro_focus);
                            if let Some(next_idx) = step_focus_index(order.len(), cur_idx, shift) {
                                s.intro_focus = order[next_idx].0;
                                s.keyboard_focus_visible = true;
                            }
                            (true, vec![DeferredAction::RenderIntro])
                        } else if vk == VK_RETURN.0 || vk == VK_SPACE.0 {
                            s.keyboard_focus_visible = true;
                            let hit = if s.intro_focus != IntroHit::None {
                                s.intro_focus
                            } else {
                                IntroHit::Dismiss
                            };
                            (true, s.activate_intro_hit(hit))
                        } else {
                            (false, Vec::new())
                        }
                    } else {
                        (false, Vec::new())
                    };
                    if !acts.is_empty() {
                        execute_actions(state, acts);
                    }
                    if handled {
                        return LRESULT(0);
                    }
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            },
        )
    }
}

fn activate_settings_hit(s: &mut AppState, hit: SettingsHit) -> Vec<DeferredAction> {
    let mut acts = Vec::new();
    let mut changed = false;
    if let Some(cap_idx) = s.hotkey_capture_row_index()
        && !matches!(hit, SettingsHit::HotkeyBadge(i) if i == cap_idx)
        && !matches!(hit, SettingsHit::HotkeyAdd)
    {
        s.cancel_hotkey_capture();
        acts.push(DeferredAction::ReregisterHotkeys);
        acts.push(DeferredAction::RenderSettings);
    }
    match hit {
        SettingsHit::Tab(tab) => {
            s.settings_tab = tab;
            s.settings_scroll_y = 0.0;
            s.settings_hover = SettingsHit::None;
            s.reset_confirm_pending = false;
            s.language_dropdown_open = false;
            if tab == SettingsTab::About {
                let _ = s.update_memory_stats();
            }
            acts.push(DeferredAction::SyncMemoryTimer);
            acts.push(DeferredAction::RenderSettings);
        }
        SettingsHit::LanguageSelector => {
            s.settings_pressed.cancel();
            s.language_dropdown_open = !s.language_dropdown_open;
            s.settings_layout_cache.invalidate();
            if s.language_dropdown_open && s.keyboard_focus_visible {
                s.settings_focus =
                    SettingsHit::LanguageOption(active_language_option_index(&s.settings));
                s.scroll_settings_focus_into_view();
            }
            acts.push(DeferredAction::RenderSettings);
        }
        SettingsHit::LanguageOption(idx) => {
            s.settings_pressed.cancel();
            s.language_dropdown_open = false;
            s.settings_focus = SettingsHit::LanguageSelector;
            s.settings_layout_cache.invalidate();
            let next_lang = if idx == 0 {
                "system".to_string()
            } else if let Some(lang) = tt_i18n::LANGUAGES.get(idx - 1) {
                lang.code.to_string()
            } else {
                "system".to_string()
            };
            acts.extend(s.apply_language_change(next_lang));
        }
        SettingsHit::ThemeSystem => {
            s.settings.theme = ThemeMode::System;
            acts.extend(s.refresh_palette());
            changed = true;
        }
        SettingsHit::ThemeDark => {
            s.settings.theme = ThemeMode::Dark;
            acts.extend(s.refresh_palette());
            changed = true;
        }
        SettingsHit::ThemeLight => {
            s.settings.theme = ThemeMode::Light;
            acts.extend(s.refresh_palette());
            changed = true;
        }
        SettingsHit::BackdropMica => {
            s.settings.backdrop = BackdropMode::Mica;
            acts.extend(s.refresh_palette());
            changed = true;
        }
        SettingsHit::BackdropAcrylic => {
            s.settings.backdrop = BackdropMode::Acrylic;
            acts.extend(s.refresh_palette());
            changed = true;
        }
        SettingsHit::BackdropSolid => {
            s.settings.backdrop = BackdropMode::Solid;
            acts.extend(s.refresh_palette());
            changed = true;
        }
        SettingsHit::OverlayStyleWin11 => {
            s.settings.overlay_style = OverlayStyle::Win11;
            changed = true;
        }
        SettingsHit::OverlayStyleClassic => {
            s.settings.overlay_style = OverlayStyle::Classic;
            changed = true;
        }
        SettingsHit::ToggleAutoLaunch => {
            let next = !s.settings.auto_launch;
            s.spawn_autolaunch_update(next);
        }
        SettingsHit::ToggleLinked => {
            s.settings.linked_levels = !s.settings.linked_levels;
            changed = true;
        }
        SettingsHit::TogglePercentage => {
            s.settings.show_percentage = !s.settings.show_percentage;
            changed = true;
        }
        SettingsHit::ToggleCompactPanel => {
            s.settings.compact_panel = !s.settings.compact_panel;
            acts.push(DeferredAction::ResizePanelIfVisible);
            changed = true;
        }
        SettingsHit::ToggleHideClosedLid => {
            s.settings.hide_closed_lid = !s.settings.hide_closed_lid;
            s.sync_worker_config();
            s.update_tray_tooltip();
            s.refresh_or_reconnect(false);
            acts.push(DeferredAction::ResizePanelIfVisible);
            changed = true;
        }
        SettingsHit::ToggleHardwareRendering => {
            s.settings.hardware_rendering = !s.settings.hardware_rendering;
            s.drop_all_render_targets();
            acts.push(DeferredAction::RenderPanel);
            changed = true;
        }
        SettingsHit::ToggleMock => {
            s.settings.use_mock_monitors = !s.settings.use_mock_monitors;
            s.restart_ipc();
            let _ = s.update_memory_stats();
            changed = true;
        }
        SettingsHit::TaskbarScrollOff => {
            s.settings.taskbar_scroll_mode = TaskbarScrollMode::Off;
            TASKBAR_SCROLL_MODE.store(TaskbarScrollMode::Off.as_u8(), Ordering::Relaxed);
            changed = true;
        }
        SettingsHit::TaskbarScrollTrayOnly => {
            s.settings.taskbar_scroll_mode = TaskbarScrollMode::TrayIconOnly;
            TASKBAR_SCROLL_MODE.store(TaskbarScrollMode::TrayIconOnly.as_u8(), Ordering::Relaxed);
            s.refresh_tray_icon_rect();
            changed = true;
        }
        SettingsHit::TaskbarScrollFull => {
            s.settings.taskbar_scroll_mode = TaskbarScrollMode::FullTaskbar;
            TASKBAR_SCROLL_MODE.store(TaskbarScrollMode::FullTaskbar.as_u8(), Ordering::Relaxed);
            TASKBAR_RECT_CACHE.refresh();
            changed = true;
        }
        SettingsHit::ToggleInvertScroll => {
            s.settings.invert_scroll = !s.settings.invert_scroll;
            changed = true;
        }
        SettingsHit::ToggleDisableOverlay => {
            s.settings.disable_overlay = !s.settings.disable_overlay;
            if s.settings.disable_overlay {
                acts.push(DeferredAction::HideOverlay);
            }
            changed = true;
        }
        SettingsHit::ToggleApplyBrightnessAtStartup => {
            s.settings.apply_brightness_at_startup = !s.settings.apply_brightness_at_startup;
            changed = true;
        }
        SettingsHit::ToggleAutoApplyBrightness => {
            s.settings.auto_apply_brightness = !s.settings.auto_apply_brightness;
            changed = true;
        }
        SettingsHit::ToggleSkipAutoApplyMonitor(i) => {
            if let Some(m) = s.monitors.get(i).cloned() {
                if s.settings
                    .skip_auto_apply_displays
                    .iter()
                    .any(|k| k == &m.key || k == &m.id)
                {
                    s.settings
                        .skip_auto_apply_displays
                        .retain(|k| k != &m.key && k != &m.id);
                } else {
                    s.settings.skip_auto_apply_displays.push(m.key);
                }
                changed = true;
            }
        }
        SettingsHit::ToggleAcBrightnessProfile => {
            s.settings.ac_brightness_profile_enabled = !s.settings.ac_brightness_profile_enabled;
            changed = true;
        }
        SettingsHit::AcBrightnessMinus => {
            s.settings.ac_brightness_level = s.settings.ac_brightness_level.saturating_sub(5);
            changed = true;
        }
        SettingsHit::AcBrightnessPlus => {
            s.settings.ac_brightness_level = (s.settings.ac_brightness_level + 5).min(100);
            changed = true;
        }
        SettingsHit::ToggleBatteryBrightnessProfile => {
            s.settings.battery_brightness_profile_enabled =
                !s.settings.battery_brightness_profile_enabled;
            changed = true;
        }
        SettingsHit::BatteryBrightnessMinus => {
            s.settings.battery_brightness_level =
                s.settings.battery_brightness_level.saturating_sub(5);
            changed = true;
        }
        SettingsHit::BatteryBrightnessPlus => {
            s.settings.battery_brightness_level =
                (s.settings.battery_brightness_level + 5).min(100);
            changed = true;
        }
        SettingsHit::TrayMiddleClickCycle => {
            s.settings.tray_middle_click_action = match s.settings.tray_middle_click_action {
                TrayMiddleClickAction::None => TrayMiddleClickAction::TogglePanel,
                TrayMiddleClickAction::TogglePanel => TrayMiddleClickAction::SleepDisplays,
                TrayMiddleClickAction::SleepDisplays => TrayMiddleClickAction::RefreshMonitors,
                TrayMiddleClickAction::RefreshMonitors => TrayMiddleClickAction::None,
            };
            changed = true;
        }
        SettingsHit::ToggleSortByWindowsLayout => {
            s.settings.sort_by_windows_layout = !s.settings.sort_by_windows_layout;
            if s.settings.sort_by_windows_layout {
                sort_monitors_by_spatial_position(&mut s.monitors);
                s.panel_layout_cache.invalidate();
                s.settings_layout_cache.invalidate();
                acts.push(DeferredAction::ResizePanelIfVisible);
            }
            changed = true;
        }
        SettingsHit::MonitorDragHandle(_) => {}
        SettingsHit::ScrollMinus => {
            s.settings.scroll_amount = s.settings.scroll_amount.saturating_sub(1).max(1);
            changed = true;
        }
        SettingsHit::ScrollPlus => {
            s.settings.scroll_amount = (s.settings.scroll_amount + 1).min(20);
            changed = true;
        }
        SettingsHit::MonitorToggleHide(i) => {
            if let Some(key) = s.monitors.get(i).map(|m| m.key.clone()) {
                AppState::toggle_in_vec(&mut s.settings.hidden_displays, &key);
                s.update_tray_tooltip();
                changed = true;
            }
        }
        SettingsHit::MonitorToggleDisableDdc(i) => {
            if let Some(key) = s.monitors.get(i).map(|m| m.key.clone()) {
                AppState::toggle_in_vec(&mut s.settings.disabled_ddc_displays, &key);
                s.sync_worker_config();
                s.refresh_or_reconnect(true);
                changed = true;
            }
        }
        SettingsHit::MonitorToggleHdrSdr(i) => {
            if let Some(key) = s.monitors.get(i).map(|m| m.key.clone()) {
                AppState::toggle_in_vec(&mut s.settings.sdr_as_main_slider, &key);
                s.panel_layout_cache.invalidate();
                changed = true;
            }
        }
        SettingsHit::MonitorToggleGamma(i) => {
            if let Some(key) = s.monitors.get(i).map(|m| m.key.clone()) {
                AppState::toggle_in_vec(&mut s.settings.gamma_as_main_slider, &key);
                s.panel_layout_cache.invalidate();
                changed = true;
            }
        }
        SettingsHit::MonitorToggleExtendMin(i) => {
            if let Some((key, ui_b)) = s.monitors.get(i).map(|m| (m.key.clone(), m.brightness)) {
                AppState::toggle_in_vec(&mut s.settings.extend_minimum_displays, &key);
                s.send_monitor_brightness(i, ui_b);
                changed = true;
            }
        }
        SettingsHit::MonitorClearQuarantine(i) => {
            if let Some(id) = s.monitors.get(i).map(|m| m.id.clone()) {
                if let Some(ipc) = s.ipc.as_ref() {
                    let _ = ipc.restart_if_disconnected();
                    ipc.clear_quarantine(id);
                }
                s.refresh_or_reconnect(true);
                changed = true;
            }
        }
        SettingsHit::MonitorMinMinus(i) => {
            if let Some(m) = s.monitors.get(i).cloned() {
                let (min, max) = resolve_remap(&s.settings, &m);
                let next_min = min.saturating_sub(5);
                set_monitor_remap(&mut s.settings, &m.key, next_min, max);
                s.send_monitor_brightness(i, m.brightness);
                changed = true;
            }
        }
        SettingsHit::MonitorMinPlus(i) => {
            if let Some(m) = s.monitors.get(i).cloned() {
                let (min, max) = resolve_remap(&s.settings, &m);
                let next_min = (min + 5).min(max);
                set_monitor_remap(&mut s.settings, &m.key, next_min, max);
                s.send_monitor_brightness(i, m.brightness);
                changed = true;
            }
        }
        SettingsHit::MonitorMaxMinus(i) => {
            if let Some(m) = s.monitors.get(i).cloned() {
                let (min, max) = resolve_remap(&s.settings, &m);
                let next_max = max.saturating_sub(5).max(min);
                set_monitor_remap(&mut s.settings, &m.key, min, next_max);
                s.send_monitor_brightness(i, m.brightness);
                changed = true;
            }
        }
        SettingsHit::MonitorMaxPlus(i) => {
            if let Some(m) = s.monitors.get(i).cloned() {
                let (min, max) = resolve_remap(&s.settings, &m);
                let next_max = (max + 5).min(100);
                set_monitor_remap(&mut s.settings, &m.key, min, next_max);
                s.send_monitor_brightness(i, m.brightness);
                changed = true;
            }
        }
        SettingsHit::MonitorExtMinBpMinus(i) => {
            if let Some(m) = s.monitors.get(i).cloned() {
                let cur = tt_core::resolve_extended_minimum_breakpoint(&s.settings, &m)
                    .unwrap_or(tt_core::EXTENDED_MINIMUM_BREAKPOINT_DEFAULT);
                let next = cur
                    .saturating_sub(5)
                    .clamp(1, EXTENDED_MINIMUM_BREAKPOINT_MAX);
                s.settings
                    .extend_minimum_breakpoints
                    .insert(m.key.clone(), next);
                let level = tt_core::effective_level(&m, &s.settings);
                s.send_monitor_brightness(i, level);
                changed = true;
            }
        }
        SettingsHit::MonitorExtMinBpPlus(i) => {
            if let Some(m) = s.monitors.get(i).cloned() {
                let cur = tt_core::resolve_extended_minimum_breakpoint(&s.settings, &m)
                    .unwrap_or(tt_core::EXTENDED_MINIMUM_BREAKPOINT_DEFAULT);
                let next = cur
                    .saturating_add(5)
                    .clamp(1, EXTENDED_MINIMUM_BREAKPOINT_MAX);
                s.settings
                    .extend_minimum_breakpoints
                    .insert(m.key.clone(), next);
                let level = tt_core::effective_level(&m, &s.settings);
                s.send_monitor_brightness(i, level);
                changed = true;
            }
        }
        SettingsHit::MonitorCalAdd(i) => {
            if let Some(m) = s.monitors.get(i).cloned() {
                let pts = s
                    .settings
                    .calibration_points
                    .entry(m.key.clone())
                    .or_default();
                let next_val = match pts.len() {
                    0 => 50.0,
                    1 => 25.0,
                    2 => 75.0,
                    _ => ((pts.len() as f64 * 15.0) % 90.0 + 5.0).clamp(0.0, 100.0),
                };
                pts.push((next_val, next_val));
                let level = tt_core::effective_level(&m, &s.settings);
                s.send_monitor_brightness(i, level);
                changed = true;
            }
        }
        SettingsHit::MonitorCalInputMinus(i) => {
            if let Some(m) = s.monitors.get(i).cloned()
                && let Some(pts) = s.settings.calibration_points.get_mut(&m.key)
                && let Some(last) = pts.last_mut()
            {
                last.0 = (last.0 - 5.0).clamp(0.0, 100.0);
                let level = tt_core::effective_level(&m, &s.settings);
                s.send_monitor_brightness(i, level);
                changed = true;
            }
        }
        SettingsHit::MonitorCalInputPlus(i) => {
            if let Some(m) = s.monitors.get(i).cloned()
                && let Some(pts) = s.settings.calibration_points.get_mut(&m.key)
                && let Some(last) = pts.last_mut()
            {
                last.0 = (last.0 + 5.0).clamp(0.0, 100.0);
                let level = tt_core::effective_level(&m, &s.settings);
                s.send_monitor_brightness(i, level);
                changed = true;
            }
        }
        SettingsHit::MonitorCalOutputMinus(i) => {
            if let Some(m) = s.monitors.get(i).cloned()
                && let Some(pts) = s.settings.calibration_points.get_mut(&m.key)
                && let Some(last) = pts.last_mut()
            {
                last.1 = (last.1 - 5.0).clamp(0.0, 100.0);
                let level = tt_core::effective_level(&m, &s.settings);
                s.send_monitor_brightness(i, level);
                changed = true;
            }
        }
        SettingsHit::MonitorCalOutputPlus(i) => {
            if let Some(m) = s.monitors.get(i).cloned()
                && let Some(pts) = s.settings.calibration_points.get_mut(&m.key)
                && let Some(last) = pts.last_mut()
            {
                last.1 = (last.1 + 5.0).clamp(0.0, 100.0);
                let level = tt_core::effective_level(&m, &s.settings);
                s.send_monitor_brightness(i, level);
                changed = true;
            }
        }
        SettingsHit::MonitorCalRemove(i) => {
            if let Some(m) = s.monitors.get(i).cloned()
                && let Some(pts) = s.settings.calibration_points.get_mut(&m.key)
                && pts.pop().is_some()
            {
                if pts.is_empty() {
                    s.settings.calibration_points.remove(&m.key);
                }
                let level = tt_core::effective_level(&m, &s.settings);
                s.send_monitor_brightness(i, level);
                changed = true;
            }
        }
        SettingsHit::MonitorCalReset(i) => {
            if let Some(m) = s.monitors.get(i).cloned()
                && s.settings.calibration_points.remove(&m.key).is_some()
            {
                let level = tt_core::effective_level(&m, &s.settings);
                s.send_monitor_brightness(i, level);
                changed = true;
            }
        }
        SettingsHit::ToggleFeatureContrast => {
            s.settings.enable_contrast = !s.settings.enable_contrast;
            s.sync_worker_config();
            acts.push(DeferredAction::ResizePanelIfVisible);
            changed = true;
        }
        SettingsHit::ToggleFeatureVolume => {
            s.settings.enable_volume = !s.settings.enable_volume;
            s.sync_worker_config();
            acts.push(DeferredAction::ResizePanelIfVisible);
            changed = true;
        }
        SettingsHit::ToggleFeatureInput => {
            s.settings.enable_input_switch = !s.settings.enable_input_switch;
            s.sync_worker_config();
            acts.push(DeferredAction::ResizePanelIfVisible);
            changed = true;
        }
        SettingsHit::ToggleFeaturePower => {
            s.settings.enable_power = !s.settings.enable_power;
            s.sync_worker_config();
            acts.push(DeferredAction::ResizePanelIfVisible);
            changed = true;
        }
        SettingsHit::ToggleCheckCurrentValues => {
            s.settings.check_current_values = !s.settings.check_current_values;
            changed = true;
        }
        SettingsHit::TimeRuleToggle(i) => {
            if let Some(r) = s.settings.adjustment_times.get_mut(i) {
                r.enabled = !r.enabled;
                s.sync_scheduler_config();
                acts.push(DeferredAction::SyncAutomationTimer);
                changed = true;
            }
        }
        SettingsHit::TimeRuleTimeMinus(i) => {
            if let Some(r) = s.settings.adjustment_times.get_mut(i) {
                if r.sun_event.is_some() {
                    r.offset_minutes = (r.offset_minutes - 5).clamp(-120, 120);
                } else {
                    let mins = tt_automation::scheduler::parse_time(&r.time).unwrap_or(480);
                    let next = (mins + 1440 - 5) % 1440;
                    r.time = format!("{:02}:{:02}", next / 60, next % 60);
                }
                s.sync_scheduler_config();
                changed = true;
            }
        }
        SettingsHit::TimeRuleEditTime(i) => {
            if s.settings
                .adjustment_times
                .get(i)
                .is_some_and(|r| r.sun_event.is_none())
            {
                acts.push(DeferredAction::PromptTimeRuleTime { index: i });
            }
        }
        SettingsHit::TimeRuleTimePlus(i) => {
            if let Some(r) = s.settings.adjustment_times.get_mut(i) {
                if r.sun_event.is_some() {
                    r.offset_minutes = (r.offset_minutes + 5).clamp(-120, 120);
                } else {
                    let mins = tt_automation::scheduler::parse_time(&r.time).unwrap_or(480);
                    let next = (mins + 5) % 1440;
                    r.time = format!("{:02}:{:02}", next / 60, next % 60);
                }
                s.sync_scheduler_config();
                changed = true;
            }
        }
        SettingsHit::TimeRuleMonitorsToggle(i) => {
            if i < s.settings.adjustment_times.len() {
                if !s.expanded_time_rules.remove(&i) {
                    s.expanded_time_rules.insert(i);
                }
                s.settings_layout_cache.invalidate();
                acts.push(DeferredAction::RenderSettings);
            }
        }
        SettingsHit::TimeRuleMonitorMinus(i, mi) => {
            if let Some((key, id)) = s.monitors.get(mi).map(|m| (m.key.clone(), m.id.clone()))
                && let Some(r) = s.settings.adjustment_times.get_mut(i)
            {
                let cur = r
                    .individual_monitors
                    .get(&key)
                    .or_else(|| r.individual_monitors.get(&id))
                    .copied()
                    .unwrap_or(r.brightness);
                let next = cur.saturating_sub(5);
                r.individual_monitors.insert(key, next);
                s.sync_scheduler_config();
                s.settings_layout_cache.invalidate();
                changed = true;
            }
        }
        SettingsHit::TimeRuleMonitorPlus(i, mi) => {
            if let Some((key, id)) = s.monitors.get(mi).map(|m| (m.key.clone(), m.id.clone()))
                && let Some(r) = s.settings.adjustment_times.get_mut(i)
            {
                let cur = r
                    .individual_monitors
                    .get(&key)
                    .or_else(|| r.individual_monitors.get(&id))
                    .copied()
                    .unwrap_or(r.brightness);
                let next = (cur + 5).min(100);
                r.individual_monitors.insert(key, next);
                s.sync_scheduler_config();
                s.settings_layout_cache.invalidate();
                changed = true;
            }
        }
        SettingsHit::TimeRuleMonitorReset(i, mi) => {
            if let Some((key, id)) = s.monitors.get(mi).map(|m| (m.key.clone(), m.id.clone()))
                && let Some(r) = s.settings.adjustment_times.get_mut(i)
            {
                let removed_key = r.individual_monitors.remove(&key).is_some();
                let removed_id = r.individual_monitors.remove(&id).is_some();
                if removed_key || removed_id {
                    s.sync_scheduler_config();
                    s.settings_layout_cache.invalidate();
                    changed = true;
                }
            }
        }
        SettingsHit::TimeRuleBrightMinus(i) => {
            if let Some(r) = s.settings.adjustment_times.get_mut(i) {
                r.brightness = r.brightness.saturating_sub(5);
                s.sync_scheduler_config();
                changed = true;
            }
        }
        SettingsHit::TimeRuleBrightPlus(i) => {
            if let Some(r) = s.settings.adjustment_times.get_mut(i) {
                r.brightness = (r.brightness + 5).min(100);
                s.sync_scheduler_config();
                changed = true;
            }
        }
        SettingsHit::TimeRuleRemove(i) => {
            if i < s.settings.adjustment_times.len() {
                s.settings.adjustment_times.remove(i);
                s.expanded_time_rules = s
                    .expanded_time_rules
                    .iter()
                    .filter_map(|&idx| {
                        if idx == i {
                            None
                        } else if idx > i {
                            Some(idx - 1)
                        } else {
                            Some(idx)
                        }
                    })
                    .collect();
                s.settings_layout_cache.invalidate();
                s.sync_scheduler_config();
                acts.push(DeferredAction::SyncAutomationTimer);
                changed = true;
            }
        }
        SettingsHit::TimeRuleAdd => {
            let idx = s.settings.adjustment_times.len();
            let (time, bright) = match idx {
                0 => ("08:00", 85),
                1 => ("18:00", 50),
                _ => ("22:00", 25),
            };
            s.settings.adjustment_times.push(AdjustmentTimeRule {
                time: time.into(),
                brightness: bright,
                enabled: true,
                ..Default::default()
            });
            s.sync_scheduler_config();
            acts.push(DeferredAction::SyncAutomationTimer);
            changed = true;
        }
        SettingsHit::SleepActionWindows => {
            s.settings.sleep_action = "ps".into();
            changed = true;
        }
        SettingsHit::SleepActionDdc => {
            s.settings.sleep_action = "ddc".into();
            changed = true;
        }
        SettingsHit::TrayStyleSun => {
            s.settings.tray_icon_style = "sun".into();
            s.update_tray_tooltip();
            changed = true;
        }
        SettingsHit::TrayStylePercent => {
            s.settings.tray_icon_style = "percent".into();
            s.update_tray_tooltip();
            changed = true;
        }
        SettingsHit::OpenSettingsFile => {
            s.open_settings_file();
        }
        SettingsHit::GenerateReport => {
            s.start_diagnostic_report();
            acts.push(DeferredAction::RenderSettings);
        }
        SettingsHit::ResetSettings => {
            s.reset_confirm_pending = true;
            s.settings_hover = SettingsHit::None;
            acts.push(DeferredAction::RenderSettings);
        }
        SettingsHit::ConfirmResetSettings => {
            s.reset_confirm_pending = false;
            s.settings_save_blocked = false;
            s.settings_hover = SettingsHit::None;
            acts.extend(s.reset_settings());
            changed = false;
            acts.push(DeferredAction::RenderSettings);
            acts.push(DeferredAction::RenderPanel);
        }
        SettingsHit::CancelResetSettings => {
            s.reset_confirm_pending = false;
            s.settings_hover = SettingsHit::None;
            acts.push(DeferredAction::RenderSettings);
        }
        SettingsHit::DismissSettingsWarning => {
            s.settings_load_warning = None;
            s.settings_save_warning = None;
            s.settings_hover = SettingsHit::None;
            acts.push(DeferredAction::RenderSettings);
        }
        SettingsHit::MonitorRename(i) => {
            acts.push(DeferredAction::PromptMonitorRename { index: i });
        }
        SettingsHit::MonitorMoveUp(i) => {
            if i > 0 && i < s.monitors.len() {
                s.monitors.swap(i, i - 1);
                s.settings.sort_by_windows_layout = false;
                s.settings.display_order = update_display_order_preserving_disconnected(
                    &s.settings.display_order,
                    &s.monitors,
                );
                s.panel_layout_cache.invalidate();
                acts.push(DeferredAction::ResizePanelIfVisible);
                changed = true;
            }
        }
        SettingsHit::MonitorMoveDown(i) => {
            if i + 1 < s.monitors.len() {
                s.monitors.swap(i, i + 1);
                s.settings.sort_by_windows_layout = false;
                s.settings.display_order = update_display_order_preserving_disconnected(
                    &s.settings.display_order,
                    &s.monitors,
                );
                s.panel_layout_cache.invalidate();
                acts.push(DeferredAction::ResizePanelIfVisible);
                changed = true;
            }
        }
        SettingsHit::MonitorCycleVcp(i) => {
            if let Some(key) = s.monitors.get(i).map(|m| m.key.clone()) {
                let cur = s.settings.user_vcp_overrides.get(&key).copied();
                let next = match cur {
                    None => Some(0x10),
                    Some(0x10) => Some(0x13),
                    Some(0x13) => Some(0x6B),
                    Some(0x6B) => Some(0x12),
                    _ => None,
                };
                if let Some(code) = next {
                    s.settings.user_vcp_overrides.insert(key, code);
                } else {
                    s.settings.user_vcp_overrides.remove(&key);
                }
                s.sync_worker_config();
                s.refresh_or_reconnect(true);
                changed = true;
            }
        }
        SettingsHit::TimeRuleCycleSun(i) => {
            if let Some(r) = s.settings.adjustment_times.get_mut(i) {
                r.sun_event = match r.sun_event.as_deref() {
                    None => Some("sunrise".into()),
                    Some("sunrise") => Some("sunset".into()),
                    Some("sunset") => Some("goldenHour".into()),
                    Some("goldenHour") => Some("dusk".into()),
                    _ => None,
                };
                s.sync_scheduler_config();
                changed = true;
            }
        }
        SettingsHit::HotkeyBadge(i) => {
            if let Some(hk) = s.settings.hotkeys.get(i) {
                let already_this = s.hotkey_capture_row_index() == Some(i);
                if !already_this {
                    s.hotkey_capture = Some(HotkeyCaptureState::Existing {
                        index: i,
                        previous_accelerator: hk.accelerator.clone(),
                    });
                    s.settings_layout_cache.invalidate();
                    acts.push(DeferredAction::SuspendHotkeys);
                    acts.push(DeferredAction::RenderSettings);
                }
            }
        }
        SettingsHit::HotkeyToggle(i) => {
            if let Some(hk) = s.settings.hotkeys.get_mut(i) {
                hk.enabled = !hk.enabled;
                acts.push(DeferredAction::ReregisterHotkeys);
                changed = true;
            }
        }
        SettingsHit::HotkeyRemove(i) => {
            if i < s.settings.hotkeys.len() {
                s.settings.hotkeys.remove(i);
                if i < s.hotkey_statuses.len() {
                    s.hotkey_statuses.remove(i);
                }
                acts.push(DeferredAction::ReregisterHotkeys);
                changed = true;
            }
        }
        SettingsHit::HotkeyCycleAction(i) => {
            if let Some(hk) = s.settings.hotkeys.get_mut(i) {
                hk.action = match hk.action.as_str() {
                    "brightness_up" => "brightness_down".into(),
                    "brightness_down" => "set_brightness".into(),
                    "set_brightness" => "cycle_brightness".into(),
                    "cycle_brightness" => "toggle_panel".into(),
                    "toggle_panel" => "turn_off_displays".into(),
                    "turn_off_displays" => "contrast_up".into(),
                    "contrast_up" => "contrast_down".into(),
                    "contrast_down" => "volume_up".into(),
                    "volume_up" => "volume_down".into(),
                    "volume_down" => "toggle_mute".into(),
                    "toggle_mute" => "set_input".into(),
                    "set_input" => "cycle_input".into(),
                    "cycle_input" => "set_vcp".into(),
                    _ => "brightness_up".into(),
                };
                if hk.action == "set_input" && hk.input_code.is_none() {
                    hk.input_code = Some(0x11);
                }
                if hk.action == "set_vcp" {
                    if hk.vcp_code.is_none() {
                        hk.vcp_code = Some(0x12);
                    }
                    if hk.vcp_value.is_none() {
                        hk.vcp_value = Some(50);
                    }
                }
                acts.push(DeferredAction::ReregisterHotkeys);
                changed = true;
            }
        }
        SettingsHit::HotkeyCycleTarget(i) => {
            let monitor_keys: Vec<String> = s.monitors.iter().map(|m| m.key.clone()).collect();
            if let Some(hk) = s.settings.hotkeys.get_mut(i)
                && hotkey_action_has_target(&hk.action)
            {
                hk.target_monitor = match hk.target_monitor.as_deref() {
                    None => Some(ACTIVE_MONITOR_TARGET.to_string()),
                    Some(ACTIVE_MONITOR_TARGET) => monitor_keys.first().cloned(),
                    Some(cur) => {
                        if let Some(pos) = monitor_keys.iter().position(|k| k == cur) {
                            monitor_keys.get(pos + 1).cloned()
                        } else {
                            None
                        }
                    }
                };
                acts.push(DeferredAction::ReregisterHotkeys);
                changed = true;
            }
        }
        SettingsHit::HotkeyPresetMinus(i) => {
            if let Some(hk) = s.settings.hotkeys.get_mut(i)
                && hotkey_action_has_preset(&hk.action)
            {
                match hk.action.as_str() {
                    "set_brightness" => {
                        hk.brightness_value = hk.brightness_value.saturating_sub(5);
                    }
                    "set_input" => {
                        let cur = hk.input_code.unwrap_or(0x11);
                        hk.input_code = Some(step_input_code(cur, -1));
                    }
                    "set_vcp" => {
                        let cur = hk.vcp_value.unwrap_or(50);
                        hk.vcp_value = Some(cur.saturating_sub(5));
                    }
                    _ => {
                        hk.cycle_presets = step_cycle_preset(&hk.cycle_presets, -1);
                    }
                }
                acts.push(DeferredAction::ReregisterHotkeys);
                changed = true;
            }
        }
        SettingsHit::HotkeyEditVcp(i) => {
            if s.settings
                .hotkeys
                .get(i)
                .is_some_and(|hk| hk.action == "set_vcp")
            {
                acts.push(DeferredAction::PromptHotkeyVcp { index: i });
            }
        }
        SettingsHit::HotkeyPresetPlus(i) => {
            if let Some(hk) = s.settings.hotkeys.get_mut(i)
                && hotkey_action_has_preset(&hk.action)
            {
                match hk.action.as_str() {
                    "set_brightness" => {
                        hk.brightness_value = (hk.brightness_value + 5).min(100);
                    }
                    "set_input" => {
                        let cur = hk.input_code.unwrap_or(0x11);
                        hk.input_code = Some(step_input_code(cur, 1));
                    }
                    "set_vcp" => {
                        let cur = hk.vcp_value.unwrap_or(50);
                        hk.vcp_value = Some(cur.saturating_add(5).min(100));
                    }
                    _ => {
                        hk.cycle_presets = step_cycle_preset(&hk.cycle_presets, 1);
                    }
                }
                acts.push(DeferredAction::ReregisterHotkeys);
                changed = true;
            }
        }
        SettingsHit::OverlayTimeoutMinus => {
            s.settings.overlay_timeout_ms =
                s.settings.overlay_timeout_ms.saturating_sub(500).max(500);
            changed = true;
        }
        SettingsHit::OverlayTimeoutPlus => {
            s.settings.overlay_timeout_ms = (s.settings.overlay_timeout_ms + 500).min(10_000);
            changed = true;
        }
        SettingsHit::TaskbarPosCycle => {
            s.settings.override_taskbar_position =
                match s.settings.override_taskbar_position.as_deref() {
                    None => Some("bottom".into()),
                    Some("bottom") => Some("top".into()),
                    Some("top") => Some("left".into()),
                    Some("left") => Some("right".into()),
                    _ => None,
                };
            acts.push(DeferredAction::ResizePanelIfVisible);
            changed = true;
        }
        SettingsHit::SunCalcLatMinus => {
            s.settings.suncalc_lat = (s.settings.suncalc_lat - 1.0).clamp(-90.0, 90.0);
            s.sync_scheduler_config();
            changed = true;
        }
        SettingsHit::SunCalcLatPlus => {
            s.settings.suncalc_lat = (s.settings.suncalc_lat + 1.0).clamp(-90.0, 90.0);
            s.sync_scheduler_config();
            changed = true;
        }
        SettingsHit::SunCalcLonMinus => {
            s.settings.suncalc_lon = (s.settings.suncalc_lon - 1.0).clamp(-180.0, 180.0);
            s.sync_scheduler_config();
            changed = true;
        }
        SettingsHit::SunCalcLonPlus => {
            s.settings.suncalc_lon = (s.settings.suncalc_lon + 1.0).clamp(-180.0, 180.0);
            s.sync_scheduler_config();
            changed = true;
        }
        SettingsHit::SunCalcEditCoords => {
            acts.push(DeferredAction::PromptSolarCoords);
        }
        SettingsHit::TimeSpeedCycle => {
            s.settings.adjustment_time_speed = match s.settings.adjustment_time_speed {
                ScheduleTransitionSpeed::Instant => ScheduleTransitionSpeed::Slow,
                ScheduleTransitionSpeed::Slow => ScheduleTransitionSpeed::Medium,
                ScheduleTransitionSpeed::Medium => ScheduleTransitionSpeed::Fast,
                ScheduleTransitionSpeed::Fast => ScheduleTransitionSpeed::VeryFast,
                ScheduleTransitionSpeed::VeryFast => ScheduleTransitionSpeed::Instant,
            };
            s.sync_scheduler_config();
            changed = true;
        }
        SettingsHit::TimeToggleAnimate => {
            s.settings.adjustment_time_animate = !s.settings.adjustment_time_animate;
            s.sync_scheduler_config();
            changed = true;
        }
        SettingsHit::TimeToggleStartupCheck => {
            s.settings.check_time_at_startup = !s.settings.check_time_at_startup;
            s.sync_scheduler_config();
            changed = true;
        }
        SettingsHit::TimeToggleWakeCatchup => {
            s.settings.check_time_at_startup_after_sleep =
                !s.settings.check_time_at_startup_after_sleep;
            s.sync_scheduler_config();
            changed = true;
        }
        SettingsHit::TimeWakeWindowMinus => {
            s.settings.wake_catchup_window_minutes = s
                .settings
                .wake_catchup_window_minutes
                .saturating_sub(15)
                .max(15);
            changed = true;
        }
        SettingsHit::TimeWakeWindowPlus => {
            s.settings.wake_catchup_window_minutes =
                (s.settings.wake_catchup_window_minutes + 15).min(240);
            changed = true;
        }
        SettingsHit::TimePriorityCycle => {
            s.settings.automation_priority = match s.settings.automation_priority {
                AutomationPriority::LightSensorWithScheduleFallback => {
                    AutomationPriority::ScheduleOverridesLightSensor
                }
                AutomationPriority::ScheduleOverridesLightSensor => {
                    AutomationPriority::ScheduleCapsLightSensor
                }
                AutomationPriority::ScheduleCapsLightSensor => {
                    AutomationPriority::LightSensorWithScheduleFallback
                }
            };
            changed = true;
        }
        SettingsHit::TimeToggleIdleDetection => {
            s.settings.idle_detection_enabled = !s.settings.idle_detection_enabled;
            acts.push(DeferredAction::SyncAutomationTimer);
            changed = true;
        }
        SettingsHit::TimeIdleTimeoutMinus => {
            s.settings.idle_timeout_minutes =
                s.settings.idle_timeout_minutes.saturating_sub(1).max(1);
            acts.push(DeferredAction::SyncAutomationTimer);
            changed = true;
        }
        SettingsHit::TimeIdleTimeoutPlus => {
            s.settings.idle_timeout_minutes = (s.settings.idle_timeout_minutes + 1).min(120);
            acts.push(DeferredAction::SyncAutomationTimer);
            changed = true;
        }
        SettingsHit::TimeIdleBrightnessMinus => {
            s.settings.idle_brightness = s.settings.idle_brightness.saturating_sub(5);
            changed = true;
        }
        SettingsHit::TimeIdleBrightnessPlus => {
            s.settings.idle_brightness = (s.settings.idle_brightness + 5).min(100);
            changed = true;
        }
        SettingsHit::TimeToggleIdleBlockFullscreen => {
            s.settings.idle_block_fullscreen = !s.settings.idle_block_fullscreen;
            changed = true;
        }
        SettingsHit::TimeToggleIdleBlockMedia => {
            s.settings.idle_block_media = !s.settings.idle_block_media;
            acts.push(DeferredAction::SyncAutomationTimer);
            changed = true;
        }
        SettingsHit::TimeTogglePauseFullscreen => {
            s.settings.pause_automation_in_fullscreen = !s.settings.pause_automation_in_fullscreen;
            changed = true;
        }
        SettingsHit::HotkeyStepMinus => {
            s.settings.hotkey_percent = s.settings.hotkey_percent.saturating_sub(1).max(1);
            changed = true;
        }
        SettingsHit::HotkeyStepPlus => {
            s.settings.hotkey_percent = (s.settings.hotkey_percent + 1).min(25);
            changed = true;
        }
        SettingsHit::ToggleHotkeysBreakLinked => {
            s.settings.hotkeys_break_linked_levels = !s.settings.hotkeys_break_linked_levels;
            changed = true;
        }
        SettingsHit::HotkeyAdd => {
            s.cancel_hotkey_capture();
            let mut next_num = s.settings.hotkeys.len() + 1;
            while s
                .settings
                .hotkeys
                .iter()
                .any(|h| h.id == format!("hk_{next_num}"))
            {
                next_num += 1;
            }
            let draft = HotkeyBinding {
                id: format!("hk_{next_num}"),
                name: format!("Shortcut {next_num}"),
                accelerator: String::new(),
                action: "toggle_panel".into(),
                enabled: true,
                ..Default::default()
            };
            s.hotkey_capture = Some(HotkeyCaptureState::NewDraft(draft));
            s.settings_layout_cache.invalidate();
            let max_scroll = s.settings_layout_cached().max_scroll;
            s.settings_scroll_y = max_scroll;
            acts.push(DeferredAction::SuspendHotkeys);
            acts.push(DeferredAction::RenderSettings);
        }
        SettingsHit::ToggleLightSensor => {
            s.settings.light_sensor.enabled = !s.settings.light_sensor.enabled;
            s.reset_light_sensor_runtime_state();
            s.sync_light_sensor_worker();
            if s.settings.light_sensor.enabled {
                s.request_light_sensor_poll();
            }
            acts.push(DeferredAction::SyncAutomationTimer);
            changed = true;
        }
        SettingsHit::SensorSourceWindows => {
            s.settings.light_sensor.source = "windows".into();
            s.reset_light_sensor_runtime_state();
            if s.settings.light_sensor.enabled {
                s.request_light_sensor_poll();
            }
            changed = true;
        }
        SettingsHit::SensorSourceFake => {
            s.settings.light_sensor.source = "fake".into();
            s.reset_light_sensor_runtime_state();
            if s.settings.light_sensor.enabled {
                s.request_light_sensor_poll();
            }
            changed = true;
        }
        SettingsHit::SensorMinLuxMinus => {
            let max_lux = s.settings.light_sensor.max_lux;
            s.settings.light_sensor.min_lux = (s.settings.light_sensor.min_lux - 25.0)
                .max(0.0)
                .min(max_lux);
            changed = true;
        }
        SettingsHit::SensorMinLuxPlus => {
            let max_lux = s.settings.light_sensor.max_lux;
            s.settings.light_sensor.min_lux = (s.settings.light_sensor.min_lux + 25.0).min(max_lux);
            changed = true;
        }
        SettingsHit::SensorMaxLuxMinus => {
            let min_lux = s.settings.light_sensor.min_lux;
            s.settings.light_sensor.max_lux = (s.settings.light_sensor.max_lux - 50.0).max(min_lux);
            changed = true;
        }
        SettingsHit::SensorMaxLuxPlus => {
            s.settings.light_sensor.max_lux =
                (s.settings.light_sensor.max_lux + 50.0).min(10_000.0);
            changed = true;
        }
        SettingsHit::SensorMinBrightMinus => {
            s.settings.light_sensor.min_brightness =
                s.settings.light_sensor.min_brightness.saturating_sub(5);
            changed = true;
        }
        SettingsHit::SensorMinBrightPlus => {
            let max_b = s.settings.light_sensor.max_brightness;
            s.settings.light_sensor.min_brightness =
                (s.settings.light_sensor.min_brightness + 5).min(max_b);
            changed = true;
        }
        SettingsHit::SensorMaxBrightMinus => {
            let min_b = s.settings.light_sensor.min_brightness;
            s.settings.light_sensor.max_brightness = s
                .settings
                .light_sensor
                .max_brightness
                .saturating_sub(5)
                .max(min_b);
            changed = true;
        }
        SettingsHit::SensorMaxBrightPlus => {
            s.settings.light_sensor.max_brightness =
                (s.settings.light_sensor.max_brightness + 5).min(100);
            changed = true;
        }
        SettingsHit::MonitorsRetry => {
            s.refresh_or_reconnect(true);
            acts.push(DeferredAction::RenderSettings);
            acts.push(DeferredAction::RenderPanel);
        }
        SettingsHit::MonitorsTroubleshootingLink => {
            open_external_url(TROUBLESHOOTING_GUIDE_URL);
        }
        SettingsHit::AboutGitHubLink => {
            open_external_url(GITHUB_REPO_URL);
        }
        SettingsHit::AboutTroubleshootingLink => {
            open_external_url(TROUBLESHOOTING_GUIDE_URL);
        }
        SettingsHit::AboutShowIntro => {
            acts.push(DeferredAction::ShowIntro);
        }
        SettingsHit::CheckOrApplyUpdate => {
            s.trigger_update_action();
            acts.push(DeferredAction::RenderSettings);
        }
        SettingsHit::CloseButton => {
            s.reset_confirm_pending = false;
            acts.push(DeferredAction::HideSettings);
        }
        SettingsHit::None => {}
    }
    if changed {
        s.save_settings();
        acts.push(DeferredAction::RenderSettings);
        acts.push(DeferredAction::RenderPanel);
    }
    s.clamp_settings_focus_state();
    acts
}

/// Pure helper applying a UIA `Action::SetValue` numeric value to any of the 14 Settings
/// spinbutton pairs. Returns `true` if a setting was modified.
fn apply_spinbutton_value_to_settings(
    settings: &mut AppSettings,
    monitors: &[MonitorInfo],
    hit: SettingsHit,
    value: f64,
) -> bool {
    if !value.is_finite() {
        return false;
    }
    match hit {
        SettingsHit::ScrollMinus | SettingsHit::ScrollPlus => {
            settings.scroll_amount = value.round().clamp(1.0, 20.0) as u8;
            true
        }
        SettingsHit::OverlayTimeoutMinus | SettingsHit::OverlayTimeoutPlus => {
            let snapped = ((value / 500.0).round() * 500.0).clamp(500.0, 10_000.0) as u64;
            settings.overlay_timeout_ms = snapped;
            true
        }
        SettingsHit::AcBrightnessMinus | SettingsHit::AcBrightnessPlus => {
            settings.ac_brightness_level = value.round().clamp(0.0, 100.0) as u8;
            true
        }
        SettingsHit::BatteryBrightnessMinus | SettingsHit::BatteryBrightnessPlus => {
            settings.battery_brightness_level = value.round().clamp(0.0, 100.0) as u8;
            true
        }
        SettingsHit::MonitorMinMinus(i) | SettingsHit::MonitorMinPlus(i) => {
            if let Some(m) = monitors.get(i) {
                let (_, max) = resolve_remap(settings, m);
                let next_min = value.round().clamp(0.0, max as f64) as u8;
                set_monitor_remap(settings, &m.key, next_min, max);
                true
            } else {
                false
            }
        }
        SettingsHit::MonitorMaxMinus(i) | SettingsHit::MonitorMaxPlus(i) => {
            if let Some(m) = monitors.get(i) {
                let (min, _) = resolve_remap(settings, m);
                let next_max = value.round().clamp(min as f64, 100.0) as u8;
                set_monitor_remap(settings, &m.key, min, next_max);
                true
            } else {
                false
            }
        }
        SettingsHit::MonitorExtMinBpMinus(i) | SettingsHit::MonitorExtMinBpPlus(i) => {
            if let Some(m) = monitors.get(i) {
                let next = (value.round() as u8).clamp(1, EXTENDED_MINIMUM_BREAKPOINT_MAX);
                settings
                    .extend_minimum_breakpoints
                    .insert(m.key.clone(), next);
                true
            } else {
                false
            }
        }
        SettingsHit::MonitorCalInputMinus(i) | SettingsHit::MonitorCalInputPlus(i) => {
            if let Some(m) = monitors.get(i)
                && let Some(pts) = settings.calibration_points.get_mut(&m.key)
                && let Some(last) = pts.last_mut()
            {
                last.0 = value.clamp(0.0, 100.0);
                true
            } else {
                false
            }
        }
        SettingsHit::MonitorCalOutputMinus(i) | SettingsHit::MonitorCalOutputPlus(i) => {
            if let Some(m) = monitors.get(i)
                && let Some(pts) = settings.calibration_points.get_mut(&m.key)
                && let Some(last) = pts.last_mut()
            {
                last.1 = value.clamp(0.0, 100.0);
                true
            } else {
                false
            }
        }
        SettingsHit::TimeRuleTimeMinus(i) | SettingsHit::TimeRuleTimePlus(i) => {
            if let Some(r) = settings.adjustment_times.get_mut(i) {
                if r.sun_event.is_some() {
                    r.offset_minutes = value.round().clamp(-120.0, 120.0) as i32;
                } else {
                    let mins = (value.round().clamp(0.0, 1439.0) as u16) % 1440;
                    r.time = format!("{:02}:{:02}", mins / 60, mins % 60);
                }
                true
            } else {
                false
            }
        }
        SettingsHit::TimeRuleBrightMinus(i) | SettingsHit::TimeRuleBrightPlus(i) => {
            if let Some(r) = settings.adjustment_times.get_mut(i) {
                r.brightness = value.round().clamp(0.0, 100.0) as u8;
                true
            } else {
                false
            }
        }
        SettingsHit::TimeRuleMonitorMinus(i, mi) | SettingsHit::TimeRuleMonitorPlus(i, mi) => {
            if let Some(m) = monitors.get(mi) {
                if let Some(r) = settings.adjustment_times.get_mut(i) {
                    r.individual_monitors
                        .insert(m.key.clone(), value.round().clamp(0.0, 100.0) as u8);
                    true
                } else {
                    false
                }
            } else {
                false
            }
        }
        SettingsHit::SunCalcLatMinus | SettingsHit::SunCalcLatPlus => {
            settings.suncalc_lat = value.clamp(-90.0, 90.0);
            true
        }
        SettingsHit::SunCalcLonMinus | SettingsHit::SunCalcLonPlus => {
            settings.suncalc_lon = value.clamp(-180.0, 180.0);
            true
        }
        SettingsHit::TimeWakeWindowMinus | SettingsHit::TimeWakeWindowPlus => {
            settings.wake_catchup_window_minutes = value.round().clamp(15.0, 240.0) as u32;
            true
        }
        SettingsHit::TimeIdleTimeoutMinus | SettingsHit::TimeIdleTimeoutPlus => {
            settings.idle_timeout_minutes = value.round().clamp(1.0, 120.0) as u32;
            true
        }
        SettingsHit::TimeIdleBrightnessMinus | SettingsHit::TimeIdleBrightnessPlus => {
            settings.idle_brightness = value.round().clamp(0.0, 100.0) as u8;
            true
        }
        SettingsHit::HotkeyPresetMinus(i) | SettingsHit::HotkeyPresetPlus(i) => {
            if let Some(hk) = settings.hotkeys.get_mut(i) {
                if hotkey_action_has_preset(&hk.action) {
                    match hk.action.as_str() {
                        "set_brightness" => {
                            hk.brightness_value = value.round().clamp(0.0, 100.0) as u8;
                        }
                        "set_input" => {
                            hk.input_code = Some(value.round().clamp(1.0, 255.0) as u16);
                        }
                        "set_vcp" => {
                            hk.vcp_value = Some(value.round().clamp(0.0, 65535.0) as u16);
                        }
                        _ => {
                            let idx = value
                                .round()
                                .clamp(0.0, (HOTKEY_CYCLE_PROFILES.len() - 1) as f64)
                                as usize;
                            hk.cycle_presets = HOTKEY_CYCLE_PROFILES[idx].to_vec();
                        }
                    }
                    true
                } else {
                    false
                }
            } else {
                false
            }
        }
        SettingsHit::HotkeyStepMinus | SettingsHit::HotkeyStepPlus => {
            settings.hotkey_percent = value.round().clamp(1.0, 25.0) as u8;
            true
        }
        SettingsHit::SensorMinLuxMinus | SettingsHit::SensorMinLuxPlus => {
            let max_lux = settings.light_sensor.max_lux;
            settings.light_sensor.min_lux = value.clamp(0.0, max_lux);
            true
        }
        SettingsHit::SensorMaxLuxMinus | SettingsHit::SensorMaxLuxPlus => {
            let min_lux = settings.light_sensor.min_lux;
            settings.light_sensor.max_lux = value.clamp(min_lux, 10_000.0);
            true
        }
        SettingsHit::SensorMinBrightMinus | SettingsHit::SensorMinBrightPlus => {
            let max_b = settings.light_sensor.max_brightness as f64;
            settings.light_sensor.min_brightness = value.round().clamp(0.0, max_b) as u8;
            true
        }
        SettingsHit::SensorMaxBrightMinus | SettingsHit::SensorMaxBrightPlus => {
            let min_b = settings.light_sensor.min_brightness as f64;
            settings.light_sensor.max_brightness = value.round().clamp(min_b, 100.0) as u8;
            true
        }
        _ => false,
    }
}

fn apply_settings_spinbutton_value(
    s: &mut AppState,
    hit: SettingsHit,
    value: f64,
) -> Vec<DeferredAction> {
    let mut acts = Vec::new();
    if !apply_spinbutton_value_to_settings(&mut s.settings, &s.monitors, hit, value) {
        return acts;
    }
    match hit {
        SettingsHit::MonitorMinMinus(i)
        | SettingsHit::MonitorMinPlus(i)
        | SettingsHit::MonitorMaxMinus(i)
        | SettingsHit::MonitorMaxPlus(i)
        | SettingsHit::MonitorExtMinBpMinus(i)
        | SettingsHit::MonitorExtMinBpPlus(i)
        | SettingsHit::MonitorCalInputMinus(i)
        | SettingsHit::MonitorCalInputPlus(i)
        | SettingsHit::MonitorCalOutputMinus(i)
        | SettingsHit::MonitorCalOutputPlus(i) => {
            if let Some(b) = s
                .monitors
                .get(i)
                .map(|m| tt_core::effective_level(m, &s.settings))
            {
                s.send_monitor_brightness(i, b);
            }
        }
        SettingsHit::TimeRuleTimeMinus(_)
        | SettingsHit::TimeRuleTimePlus(_)
        | SettingsHit::TimeRuleBrightMinus(_)
        | SettingsHit::TimeRuleBrightPlus(_)
        | SettingsHit::TimeRuleMonitorMinus(_, _)
        | SettingsHit::TimeRuleMonitorPlus(_, _) => {
            s.sync_scheduler_config();
            s.settings_layout_cache.invalidate();
        }
        SettingsHit::SunCalcLatMinus
        | SettingsHit::SunCalcLatPlus
        | SettingsHit::SunCalcLonMinus
        | SettingsHit::SunCalcLonPlus => {
            s.sync_scheduler_config();
        }
        SettingsHit::TimeIdleTimeoutMinus | SettingsHit::TimeIdleTimeoutPlus => {
            acts.push(DeferredAction::SyncAutomationTimer);
        }
        SettingsHit::HotkeyPresetMinus(_) | SettingsHit::HotkeyPresetPlus(_) => {
            acts.push(DeferredAction::ReregisterHotkeys);
        }
        _ => {}
    }
    s.save_settings();
    acts.push(DeferredAction::RenderSettings);
    acts.push(DeferredAction::RenderPanel);
    s.clamp_settings_focus_state();
    acts
}

fn step_cycle_preset(current: &[u8], delta: isize) -> Vec<u8> {
    let cur_idx = HOTKEY_CYCLE_PROFILES
        .iter()
        .position(|&p| p == current)
        .unwrap_or(0) as isize;
    let next_idx = (cur_idx + delta).rem_euclid(HOTKEY_CYCLE_PROFILES.len() as isize) as usize;
    HOTKEY_CYCLE_PROFILES[next_idx].to_vec()
}

fn to_scheduler_speed(speed: ScheduleTransitionSpeed) -> AdjustmentSpeed {
    match speed {
        ScheduleTransitionSpeed::Instant => AdjustmentSpeed::Instant,
        ScheduleTransitionSpeed::Slow => AdjustmentSpeed::Slow,
        ScheduleTransitionSpeed::Medium => AdjustmentSpeed::Medium,
        ScheduleTransitionSpeed::Fast => AdjustmentSpeed::Fast,
        ScheduleTransitionSpeed::VeryFast => AdjustmentSpeed::VeryFast,
    }
}

fn to_arbitration_mode(priority: AutomationPriority) -> ArbitrationMode {
    match priority {
        AutomationPriority::LightSensorWithScheduleFallback => {
            ArbitrationMode::LightSensorWithScheduleFallback
        }
        AutomationPriority::ScheduleOverridesLightSensor => {
            ArbitrationMode::ScheduleOverridesLightSensor
        }
        AutomationPriority::ScheduleCapsLightSensor => ArbitrationMode::ScheduleCapsLightSensor,
    }
}

fn build_scheduler_config(settings: &AppSettings) -> SchedulerConfig {
    let events: Vec<AdjustmentEvent> = settings
        .adjustment_times
        .iter()
        .filter(|r| r.enabled)
        .map(|r| {
            let sun_calc = r.sun_event.clone().filter(|s| !s.is_empty());
            AdjustmentEvent {
                time: r.time.clone(),
                use_sun_calc: sun_calc.is_some(),
                sun_calc,
                offset: r.offset_minutes,
                brightness: r.brightness.min(100),
                monitors: r
                    .individual_monitors
                    .iter()
                    .map(|(k, &v)| (k.clone(), v as i16))
                    .collect(),
            }
        })
        .collect();
    let has_individual = events.iter().any(|e| !e.monitors.is_empty());
    SchedulerConfig {
        adjustment_times: events,
        adjustment_time_individual_displays: has_individual,
        adjustment_time_speed: to_scheduler_speed(settings.adjustment_time_speed),
        adjustment_time_animate: settings.adjustment_time_animate,
        adjustment_time_latitude: settings.suncalc_lat,
        adjustment_time_longitude: settings.suncalc_lon,
        check_time_at_startup: settings.check_time_at_startup,
        check_time_at_startup_after_sleep: settings.check_time_at_startup_after_sleep,
    }
}

fn windows_utc_offset_minutes(utc_ms: i64) -> i32 {
    let (year, month, day, hour, minute, second) = unix_ms_to_date(utc_ms);
    if !(1601..=30827).contains(&year) {
        return 0;
    }
    let utc_st = SYSTEMTIME {
        wYear: year as u16,
        wMonth: month as u16,
        wDayOfWeek: 0,
        wDay: day as u16,
        wHour: hour as u16,
        wMinute: minute as u16,
        wSecond: second as u16,
        wMilliseconds: 0,
    };
    let mut local_st = SYSTEMTIME::default();
    let ok = unsafe { SystemTimeToTzSpecificLocalTime(None, &utc_st, &mut local_st) }.is_ok();
    if !ok {
        return 0;
    }
    let utc_aligned_ms = date_to_unix_ms(year, month, day, hour, minute, second);
    let local_ms = date_to_unix_ms(
        local_st.wYear as i32,
        local_st.wMonth as u32,
        local_st.wDay as u32,
        local_st.wHour as u32,
        local_st.wMinute as u32,
        local_st.wSecond as u32,
    );
    ((local_ms - utc_aligned_ms) / 60_000) as i32
}

fn windows_local_time_snapshot() -> LocalTimeSnapshot {
    let local_st = unsafe { GetLocalTime() };
    let unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let utc_offset_minutes = windows_utc_offset_minutes(unix_ms);
    LocalTimeSnapshot {
        day: local_st.wDay as u32,
        hour: local_st.wHour as u32,
        minute: local_st.wMinute as u32,
        unix_ms,
        utc_offset_minutes,
    }
}

fn post_update_wakeup(hwnd_val: isize) {
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
            HWND(hwnd_val as *mut _),
            WM_APP_UPDATE,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum D2dPostDrawAction {
    ValidateClientRegion,
    ResetAndInvalidate,
}

fn post_d2d_end_draw_action(end_draw_ok: bool) -> D2dPostDrawAction {
    if end_draw_ok {
        D2dPostDrawAction::ValidateClientRegion
    } else {
        D2dPostDrawAction::ResetAndInvalidate
    }
}

fn should_sync_a11y(window_visible: bool) -> bool {
    window_visible
}

fn intro_client_dip_for_hwnd(intro_hwnd: HWND, text_scale: f32) -> (f32, f32) {
    let mut rc = RECT::default();
    let dpi = window_dpi(intro_hwnd);
    let scale = (dpi / 96.0).max(1.0);
    unsafe {
        let _ = GetClientRect(intro_hwnd, &mut rc);
    }
    let w = (rc.right - rc.left) as f32 / scale;
    let h = (rc.bottom - rc.top) as f32 / scale;
    let (def_w, def_h) = intro_dimensions(text_scale);
    (
        if w > 100.0 { w } else { def_w },
        if h > 100.0 { h } else { def_h },
    )
}

fn settings_live_status_text_for(
    active_warning: Option<&str>,
    report_status: Option<&str>,
    update_status: &UpdateStatus,
    sensor_status: Option<(Option<f64>, Option<&SensorError>)>,
    catalog: &Catalog,
    panel_strings: &PanelStrings,
) -> String {
    if let Some(w) = active_warning {
        return w.to_string();
    }
    if let Some(r) = report_status {
        return r.to_string();
    }
    let update_text = match update_status {
        UpdateStatus::Idle => String::new(),
        UpdateStatus::Checking => catalog.t("TT_UPDATE_CHECKING").to_string(),
        UpdateStatus::UpToDate { current } => {
            format!("{} (v{current})", panel_strings.up_to_date_label)
        }
        UpdateStatus::Available { manifest } => format!(
            "{} v{}",
            panel_strings.update_available_label, manifest.version
        ),
        UpdateStatus::Downloading { version, percent } => {
            let pct_s = percent.to_string();
            catalog.t_fmt(
                "TT_UPDATE_DOWNLOADING",
                &[("version", version.as_str()), ("percent", pct_s.as_str())],
            )
        }
        UpdateStatus::ReadyToInstall { version, .. } => {
            catalog.t_fmt("TT_UPDATE_INSTALLING", &[("version", version.as_str())])
        }
        UpdateStatus::Error(err) => catalog.t_fmt("TT_UPDATE_ERROR", &[("error", err.as_str())]),
    };
    if !update_text.is_empty() {
        return update_text;
    }
    if let Some((current_lux, current_sensor_error)) = sensor_status {
        if let Some(err) = current_sensor_error {
            return format_sensor_error(err, panel_strings).to_string();
        }
        if current_lux.is_some() {
            return format_sensor_reading_line(current_lux, None, panel_strings);
        }
    }
    String::new()
}

fn update_button_state_for(
    update_status: &UpdateStatus,
    catalog: &Catalog,
    panel_strings: &PanelStrings,
) -> (String, bool) {
    match update_status {
        UpdateStatus::Idle | UpdateStatus::UpToDate { .. } | UpdateStatus::Error(_) => {
            (panel_strings.check_updates_label.to_string(), true)
        }
        UpdateStatus::Checking => (catalog.t("TT_UPDATE_CHECKING").to_string(), false),
        UpdateStatus::Available { .. } => {
            (catalog.t("TT_UPDATE_DOWNLOAD_INSTALL").to_string(), true)
        }
        UpdateStatus::Downloading { percent, .. } => (format!("{percent}%"), false),
        UpdateStatus::ReadyToInstall { .. } => {
            (catalog.t("TT_UPDATE_RESTARTING").to_string(), false)
        }
    }
}

unsafe fn draw_d2d_frame(
    slot: &mut RenderTargetSlot,
    res: &RenderResources,
    hwnd: HWND,
    dpi: f32,
    hardware_rendering: bool,
    draw: impl FnOnce(&ID2D1RenderTarget, &mut BrushCache),
) {
    unsafe {
        let Some(rt) = ensure_rt(slot, res, hwnd, dpi, hardware_rendering) else {
            return;
        };
        rt.BeginDraw();
        if let Ok(base) = windows::core::Interface::cast::<ID2D1RenderTarget>(&rt) {
            draw(&base, &mut slot.brushes);
        }
        match post_d2d_end_draw_action(rt.EndDraw(None, None).is_ok()) {
            D2dPostDrawAction::ValidateClientRegion => {
                let _ = ValidateRect(hwnd, None);
            }
            D2dPostDrawAction::ResetAndInvalidate => {
                slot.clear();
                let _ = InvalidateRect(hwnd, None, false);
            }
        }
    }
}

fn ensure_rt(
    slot: &mut RenderTargetSlot,
    res: &RenderResources,
    hwnd: HWND,
    dpi: f32,
    hardware_rendering: bool,
) -> Option<ID2D1HwndRenderTarget> {
    if let Some(rt) = slot.rt.as_ref() {
        unsafe {
            rt.SetDpi(dpi, dpi);
        }
        return Some(rt.clone());
    }
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let w = (rc.right - rc.left).max(1) as u32;
        let h = (rc.bottom - rc.top).max(1) as u32;
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U {
                width: w,
                height: h,
            },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        for &rt_type in render_target_type_candidates(hardware_rendering) {
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: rt_type,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi,
                dpiY: dpi,
                ..Default::default()
            };
            if let Ok(rt) = res
                .d2d_factory
                .CreateHwndRenderTarget(&rt_props, &hwnd_props)
            {
                slot.brushes.clear();
                slot.rt = Some(rt.clone());
                return Some(rt);
            }
        }
        None
    }
}

fn resize_rt(slot: &mut RenderTargetSlot, hwnd: HWND) {
    if let Some(rt) = slot.rt.as_ref() {
        unsafe {
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let w = (rc.right - rc.left).max(1) as u32;
            let h = (rc.bottom - rc.top).max(1) as u32;
            let _ = rt.Resize(&D2D_SIZE_U {
                width: w,
                height: h,
            });
        }
    }
}

enum RenameResult {
    Set(String),
    Reset,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RenameDialogStrings {
    title: String,
    label: String,
    ok: String,
    cancel: String,
    reset: String,
}

fn build_rename_dialog_strings(catalog: &Catalog) -> RenameDialogStrings {
    let pick = |key: &str, fallback: &str| -> String {
        debug_assert!(
            UI_I18N_KEYS.contains(&key),
            "translation key {key} must be listed in UI_I18N_KEYS"
        );
        let s = catalog.t(key);
        if !s.is_empty() && s != key {
            s.to_string()
        } else {
            fallback.to_string()
        }
    };
    RenameDialogStrings {
        title: pick("SETTINGS_MONITORS_RENAME_TITLE", "Rename Display"),
        label: pick("SETTINGS_MONITORS_ENTER_NAME", "Display name:"),
        ok: pick("GENERIC_OK", "OK"),
        cancel: pick("GENERIC_CANCEL", "Cancel"),
        reset: pick("GENERIC_CLEAR", "Clear"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RenameDialogRect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RenameDialogLayout {
    client_w: i32,
    client_h: i32,
    font_height: i32,
    label: RenameDialogRect,
    edit: RenameDialogRect,
    reset_btn: RenameDialogRect,
    cancel_btn: RenameDialogRect,
    ok_btn: RenameDialogRect,
}

fn slider_arrow_delta(vk: u16, small_step: i32, is_rtl: bool) -> Option<i32> {
    if vk == VK_LEFT.0 {
        Some(if is_rtl { small_step } else { -small_step })
    } else if vk == VK_RIGHT.0 {
        Some(if is_rtl { -small_step } else { small_step })
    } else if vk == VK_DOWN.0 {
        Some(-small_step)
    } else if vk == VK_UP.0 {
        Some(small_step)
    } else {
        None
    }
}

fn compute_rename_dialog_layout(dpi: f32, text_scale: f32) -> RenameDialogLayout {
    let scale = (dpi / 96.0).max(0.5);
    let ts = text_scale.clamp(1.0, 2.25);
    let px = |dip: f32| (dip * scale).round() as i32;
    let margin = px(16.0);
    let btn_gap = px(8.0);
    let btn_w = px((84.0 * ts).round()).max(px(MIN_TARGET_SIZE_DIP));
    let btn_h = px((30.0 * ts).round()).max(px(MIN_TARGET_SIZE_DIP));
    let min_client_w = margin * 2 + btn_w * 3 + btn_gap * 2 + px(8.0);
    let client_w = px((340.0 * ts).round()).max(min_client_w);
    let content_w = client_w - margin * 2;
    let label_h = px((20.0 * ts).ceil());
    let edit_h = px((28.0 * ts).ceil()).max(px(MIN_TARGET_SIZE_DIP));
    let label_y = px(14.0);
    let edit_y = label_y + label_h + px(6.0);
    let btn_y = edit_y + edit_h + px(16.0);
    let client_h = btn_y + btn_h + px(16.0);
    let ok_x = client_w - margin - btn_w;
    let cancel_x = ok_x - btn_gap - btn_w;
    RenameDialogLayout {
        client_w,
        client_h,
        font_height: -px((14.0 * ts).round()).max(10),
        label: RenameDialogRect {
            x: margin,
            y: label_y,
            w: content_w,
            h: label_h,
        },
        edit: RenameDialogRect {
            x: margin,
            y: edit_y,
            w: content_w,
            h: edit_h,
        },
        reset_btn: RenameDialogRect {
            x: margin,
            y: btn_y,
            w: btn_w,
            h: btn_h,
        },
        cancel_btn: RenameDialogRect {
            x: cancel_x,
            y: btn_y,
            w: btn_w,
            h: btn_h,
        },
        ok_btn: RenameDialogRect {
            x: ok_x,
            y: btn_y,
            w: btn_w,
            h: btn_h,
        },
    }
}

struct OwnerEnableGuard(HWND);

impl Drop for OwnerEnableGuard {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                let _ = EnableWindow(self.0, true);
            }
        }
    }
}

struct FontGuard(HFONT);

impl Drop for FontGuard {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                let _ = DeleteObject(self.0);
            }
        }
    }
}

struct BrushGuard(HBRUSH);

impl Drop for BrushGuard {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                let _ = DeleteObject(self.0);
            }
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

const MODAL_TEXT_BUF_LEN: usize = 256;
const MODAL_RENAME_MAX_CHARS: usize = 128;
const MODAL_COORDS_MAX_CHARS: usize = 32;
const MODAL_TIME_MAX_CHARS: usize = 32;
const MODAL_VCP_MAX_CHARS: usize = 32;

const RENAME_LABEL_ID: usize = 2000;
const RENAME_EDIT_ID: usize = 2001;
const RENAME_RESET_ID: usize = 3;

const MODAL_OK_ID: usize = 1;
const MODAL_CANCEL_ID: usize = 2;
const MODAL_GET_LOC_ID: usize = 3;
const MODAL_EDIT1_ID: usize = 2101;
const MODAL_EDIT2_ID: usize = 2102;
const MODAL_HINT_ID: usize = 2103;

#[derive(Clone, Debug, PartialEq, Eq)]
struct CoordsDialogStrings {
    title: String,
    get_location: String,
    latitude: String,
    longitude: String,
    save: String,
    cancel: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct VcpDialogStrings {
    title: String,
    save: String,
    cancel: String,
}

#[derive(Clone, Copy)]
struct ModalDialogContext {
    owner: HWND,
    palette: Palette,
    is_win11: bool,
    is_rtl: bool,
    text_scale: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ModalGdiColors {
    dialog_bg: COLORREF,
    text_fg: COLORREF,
    edit_bg: COLORREF,
    edit_fg: COLORREF,
    btn_bg: COLORREF,
    btn_fg: COLORREF,
}

fn d2d_color_to_colorref(c: D2D1_COLOR_F) -> COLORREF {
    let r = (c.r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (c.g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (c.b.clamp(0.0, 1.0) * 255.0).round() as u32;
    COLORREF(r | (g << 8) | (b << 16))
}

fn d2d_color_over_to_colorref(fg: D2D1_COLOR_F, bg: D2D1_COLOR_F) -> COLORREF {
    let a = fg.a.clamp(0.0, 1.0);
    let inv = 1.0 - a;
    d2d_color_to_colorref(D2D1_COLOR_F {
        r: fg.r * a + bg.r * inv,
        g: fg.g * a + bg.g * inv,
        b: fg.b * a + bg.b * inv,
        a: 1.0,
    })
}

impl ModalGdiColors {
    fn from_palette(palette: &Palette) -> Self {
        let dialog_bg = d2d_color_to_colorref(palette.window_bg_solid);
        let text_fg = d2d_color_to_colorref(palette.text_primary);
        if palette.is_high_contrast {
            Self {
                dialog_bg,
                text_fg,
                edit_bg: dialog_bg,
                edit_fg: text_fg,
                btn_bg: d2d_color_to_colorref(palette.button_bg),
                btn_fg: d2d_color_to_colorref(palette.button_border),
            }
        } else {
            let edit_bg = if palette.is_dark {
                d2d_color_over_to_colorref(palette.card_bg, palette.window_bg_solid)
            } else {
                d2d_color_over_to_colorref(palette.button_bg, palette.window_bg_solid)
            };
            let btn_bg = d2d_color_over_to_colorref(palette.button_bg, palette.window_bg_solid);
            Self {
                dialog_bg,
                text_fg,
                edit_bg,
                edit_fg: text_fg,
                btn_bg,
                btn_fg: text_fg,
            }
        }
    }
}

struct ModalBrushSet {
    dialog_bg: BrushGuard,
    edit_bg: BrushGuard,
}

impl ModalBrushSet {
    unsafe fn new(colors: ModalGdiColors) -> Self {
        unsafe {
            Self {
                dialog_bg: BrushGuard(CreateSolidBrush(colors.dialog_bg)),
                edit_bg: BrushGuard(CreateSolidBrush(colors.edit_bg)),
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum ModalSizing {
    Dip { client_w: f32, client_h: f32 },
    RenameLayout,
}

#[derive(Clone, Copy, Debug)]
enum RenameControlSlot {
    Label,
    Edit,
    ResetBtn,
    CancelBtn,
    OkBtn,
}

#[derive(Clone, Copy, Debug)]
enum ModalChildPlacement {
    Dip { x: f32, y: f32, w: f32, h: f32 },
    Rename(RenameControlSlot),
}

impl ModalChildPlacement {
    const fn dip(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self::Dip { x, y, w, h }
    }
}

fn compute_modal_dip_scale(dpi: f32, text_scale: f32) -> f32 {
    (dpi / 96.0).max(0.5) * text_scale.clamp(1.0, 2.0)
}

fn compute_modal_dip_font_height(dpi: f32, text_scale: f32) -> i32 {
    let scale = compute_modal_dip_scale(dpi, text_scale);
    -((13.0 * scale).round() as i32).max(12)
}

fn scale_modal_dip_rect(x: f32, y: f32, w: f32, h: f32, scale: f32) -> RenameDialogRect {
    RenameDialogRect {
        x: (x * scale).round() as i32,
        y: (y * scale).round() as i32,
        w: (w * scale).round() as i32,
        h: (h * scale).round() as i32,
    }
}

fn compute_modal_metrics(sizing: ModalSizing, dpi: f32, text_scale: f32) -> (i32, i32, i32) {
    match sizing {
        ModalSizing::Dip { client_w, client_h } => {
            let scale = compute_modal_dip_scale(dpi, text_scale);
            let cw = (client_w * scale).round() as i32;
            let ch = (client_h * scale).round() as i32;
            let font_h = compute_modal_dip_font_height(dpi, text_scale);
            (cw, ch, font_h)
        }
        ModalSizing::RenameLayout => {
            let layout = compute_rename_dialog_layout(dpi, text_scale);
            (layout.client_w, layout.client_h, layout.font_height)
        }
    }
}

fn resolve_child_rect(
    placement: ModalChildPlacement,
    dpi: f32,
    text_scale: f32,
) -> RenameDialogRect {
    match placement {
        ModalChildPlacement::Dip { x, y, w, h } => {
            let scale = compute_modal_dip_scale(dpi, text_scale);
            scale_modal_dip_rect(x, y, w, h, scale)
        }
        ModalChildPlacement::Rename(slot) => {
            let layout = compute_rename_dialog_layout(dpi, text_scale);
            match slot {
                RenameControlSlot::Label => layout.label,
                RenameControlSlot::Edit => layout.edit,
                RenameControlSlot::ResetBtn => layout.reset_btn,
                RenameControlSlot::CancelBtn => layout.cancel_btn,
                RenameControlSlot::OkBtn => layout.ok_btn,
            }
        }
    }
}

unsafe fn create_modal_font(font_height: i32) -> HFONT {
    unsafe {
        CreateFontW(
            font_height,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            w!("Segoe UI"),
        )
    }
}

fn read_hwnd_text(hwnd: HWND) -> String {
    let mut buf = [0u16; MODAL_TEXT_BUF_LEN];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..len as usize])
        .trim()
        .to_string()
}

fn set_hwnd_text(hwnd: HWND, text: &str) {
    if !hwnd.0.is_null() {
        let wide = to_wide_null(text);
        unsafe {
            let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
        }
    }
}

fn announce_modal_status(hint_label: HWND, message: &str) {
    set_hwnd_text(hint_label, message);
    if hint_label.0.is_null() {
        return;
    }
    unsafe {
        let mut notified_uia = false;
        if UiaClientsAreListening().as_bool()
            && let Ok(provider) = UiaHostProviderFromHwnd(hint_label)
        {
            let msg_bstr = BSTR::from(message);
            let activity_id = BSTR::from("TwinkleTrayModalStatus");
            if UiaRaiseNotificationEvent(
                &provider,
                NotificationKind_Other,
                NotificationProcessing_ImportantMostRecent,
                &msg_bstr,
                &activity_id,
            )
            .is_ok()
            {
                notified_uia = true;
            }
        }
        if !notified_uia {
            NotifyWinEvent(
                EVENT_OBJECT_LIVEREGIONCHANGED,
                hint_label,
                OBJID_CLIENT.0,
                CHILDID_SELF as i32,
            );
        }
    }
}

fn report_modal_error(hint_label: HWND, failing_edit: HWND, message: &str) {
    announce_modal_status(hint_label, message);
    if !failing_edit.0.is_null() {
        unsafe {
            let _ = SetFocus(failing_edit);
            let _ = SendMessageW(failing_edit, EM_SETSEL, WPARAM(0), LPARAM(-1));
        }
    }
}

enum ModalAction<T> {
    Continue,
    Finish(Option<T>),
}

trait ModalDialogHandler {
    type Output;
    fn on_command(&mut self, cmd_id: usize) -> ModalAction<Self::Output>;
}

struct ModalFrameSpec<'a> {
    ctx: ModalDialogContext,
    class_name: PCWSTR,
    title: &'a str,
    sizing: ModalSizing,
}

struct ModalState<H: ModalDialogHandler> {
    handler: H,
    result: Option<H::Output>,
    done: bool,
    sizing: ModalSizing,
    text_scale: f32,
    colors: ModalGdiColors,
    brushes: ModalBrushSet,
    font_guard: FontGuard,
    children: Vec<(HWND, ModalChildPlacement)>,
}

unsafe extern "system" fn modal_dlg_proc<H: ModalDialogHandler>(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if msg == WM_CREATE {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return LRESULT(0);
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ModalState<H>;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let st = &mut *ptr;
        match msg {
            WM_COMMAND => {
                let cmd = wparam.0 & 0xFFFF;
                if cmd == MODAL_CANCEL_ID {
                    st.result = None;
                    st.done = true;
                } else if let ModalAction::Finish(res) = st.handler.on_command(cmd) {
                    st.result = res;
                    st.done = true;
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                st.result = None;
                st.done = true;
                LRESULT(0)
            }
            WM_ERASEBKGND => {
                let hdc = HDC(wparam.0 as *mut _);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let _ = FillRect(hdc, &rc, st.brushes.dialog_bg.0);
                LRESULT(1)
            }
            WM_CTLCOLORDLG => LRESULT(st.brushes.dialog_bg.0 .0 as isize),
            WM_CTLCOLORSTATIC => {
                let hdc = HDC(wparam.0 as *mut _);
                SetTextColor(hdc, st.colors.text_fg);
                SetBkColor(hdc, st.colors.dialog_bg);
                SetBkMode(hdc, OPAQUE);
                LRESULT(st.brushes.dialog_bg.0 .0 as isize)
            }
            WM_CTLCOLOREDIT => {
                let hdc = HDC(wparam.0 as *mut _);
                SetTextColor(hdc, st.colors.edit_fg);
                SetBkColor(hdc, st.colors.edit_bg);
                SetBkMode(hdc, OPAQUE);
                LRESULT(st.brushes.edit_bg.0 .0 as isize)
            }
            WM_CTLCOLORBTN => {
                let hdc = HDC(wparam.0 as *mut _);
                SetTextColor(hdc, st.colors.btn_fg);
                SetBkColor(hdc, st.colors.btn_bg);
                SetBkMode(hdc, OPAQUE);
                LRESULT(st.brushes.dialog_bg.0 .0 as isize)
            }
            WM_DPICHANGED => {
                apply_dpi_suggested_rect(hwnd, lparam);
                let new_dpi_u16 = (wparam.0 & 0xFFFF) as u16;
                let new_dpi = if new_dpi_u16 > 0 {
                    new_dpi_u16 as f32
                } else {
                    window_dpi(hwnd)
                };
                let (_, _, new_font_h) = compute_modal_metrics(st.sizing, new_dpi, st.text_scale);
                let new_font = create_modal_font(new_font_h);
                let active_font = if !new_font.0.is_null() {
                    new_font
                } else {
                    st.font_guard.0
                };
                for &(child, placement) in &st.children {
                    if !active_font.0.is_null() {
                        let _ = SendMessageW(
                            child,
                            WM_SETFONT,
                            WPARAM(active_font.0 as usize),
                            LPARAM(0),
                        );
                    }
                    let rc = resolve_child_rect(placement, new_dpi, st.text_scale);
                    let _ = SetWindowPos(
                        child,
                        None,
                        rc.x,
                        rc.y,
                        rc.w,
                        rc.h,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                if !new_font.0.is_null() {
                    st.font_guard = FontGuard(new_font);
                }
                let _ = InvalidateRect(hwnd, None, true);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

struct ModalDialogHost<H: ModalDialogHandler> {
    hwnd: HWND,
    hinstance: HINSTANCE,
    dpi: f32,
    text_scale: f32,
    state_ptr: *mut ModalState<H>,
}

struct LabeledEditSpec<'a> {
    label_text: &'a str,
    label_placement: ModalChildPlacement,
    label_id: Option<usize>,
    initial_value: &'a str,
    edit_placement: ModalChildPlacement,
    edit_id: usize,
    max_chars: usize,
}

impl<H: ModalDialogHandler> ModalDialogHost<H> {
    fn run(
        spec: ModalFrameSpec<'_>,
        handler: H,
        build: impl FnOnce(&mut ModalDialogHost<H>) -> Option<HWND>,
    ) -> Option<H::Output> {
        unsafe {
            let hinstance: HINSTANCE = GetModuleHandleW(None).ok()?.into();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(modal_dlg_proc::<H>),
                hInstance: hinstance,
                hCursor: LoadCursorW(None, IDC_ARROW).ok()?,
                lpszClassName: spec.class_name,
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);

            let owner = spec.ctx.owner;
            let dpi = window_dpi(owner);
            let (cw, ch, font_h) = compute_modal_metrics(spec.sizing, dpi, spec.ctx.text_scale);
            let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE;
            let mut ex_style = WINDOW_EX_STYLE::default();
            if spec.ctx.is_rtl {
                ex_style |= WS_EX_LAYOUTRTL;
            }
            let mut win_rc = RECT {
                left: 0,
                top: 0,
                right: cw,
                bottom: ch,
            };
            let _ = AdjustWindowRectExForDpi(&mut win_rc, style, false, ex_style, dpi as u32);
            let mut w = (win_rc.right - win_rc.left).max(cw);
            let mut h = (win_rc.bottom - win_rc.top).max(ch);

            let mut owner_rect = RECT::default();
            let _ = GetWindowRect(owner, &mut owner_rect);
            let mut x = owner_rect.left + ((owner_rect.right - owner_rect.left) - w) / 2;
            let mut y = owner_rect.top + ((owner_rect.bottom - owner_rect.top) - h) / 2;

            let hmon = MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                let work = mi.rcWork;
                let work_w = (work.right - work.left).max(240);
                let work_h = (work.bottom - work.top).max(160);
                w = w.min(work_w);
                h = h.min(work_h);
                let max_x = (work.right - w).max(work.left);
                let max_y = (work.bottom - h).max(work.top);
                x = x.clamp(work.left, max_x);
                y = y.clamp(work.top, max_y);
            }

            if !owner.0.is_null() {
                let _ = EnableWindow(owner, false);
            }
            let owner_guard = OwnerEnableGuard(owner);

            let colors = ModalGdiColors::from_palette(&spec.ctx.palette);
            let brushes = ModalBrushSet::new(colors);
            let font_guard = FontGuard(create_modal_font(font_h));
            let mut modal_state = ModalState {
                handler,
                result: None,
                done: false,
                sizing: spec.sizing,
                text_scale: spec.ctx.text_scale,
                colors,
                brushes,
                font_guard,
                children: Vec::with_capacity(8),
            };
            let state_ptr: *mut ModalState<H> = &mut modal_state;

            let title_w = to_wide_null(spec.title);
            let hwnd = CreateWindowExW(
                ex_style,
                spec.class_name,
                PCWSTR(title_w.as_ptr()),
                style,
                x,
                y,
                w,
                h,
                owner,
                None,
                hinstance,
                Some(state_ptr.cast()),
            )
            .ok()?;

            apply_dwm_styling(
                hwnd,
                spec.ctx.palette.is_dark,
                BackdropMode::Solid,
                spec.ctx.is_win11,
            );

            let mut host = ModalDialogHost {
                hwnd,
                hinstance,
                dpi,
                text_scale: spec.ctx.text_scale,
                state_ptr,
            };
            let focus_child = match build(&mut host) {
                Some(child) => child,
                None => {
                    let _ = DestroyWindow(hwnd);
                    drop(modal_state);
                    drop(owner_guard);
                    if !owner.0.is_null() {
                        let _ = SetForegroundWindow(owner);
                    }
                    return None;
                }
            };

            let _ = InvalidateRect(hwnd, None, true);
            let _ = SetFocus(focus_child);
            let _ = SendMessageW(focus_child, EM_SETSEL, WPARAM(0), LPARAM(-1));
            let _ = SetForegroundWindow(hwnd);

            let mut msg = MSG::default();
            let mut received_quit: Option<i32> = None;
            loop {
                if (*state_ptr).done {
                    break;
                }
                let ret = GetMessageW(&mut msg, None, 0, 0);
                if ret.0 == 0 {
                    received_quit = Some(msg.wParam.0 as i32);
                    break;
                }
                if ret.0 == -1 {
                    break;
                }
                if !IsDialogMessageW(hwnd, &msg).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            let _ = DestroyWindow(hwnd);
            let result = modal_state.result.take();
            drop(modal_state);
            drop(owner_guard);
            if !owner.0.is_null() {
                let _ = SetForegroundWindow(owner);
            }
            if let Some(code) = received_quit {
                PostQuitMessage(code);
            }
            result
        }
    }

    fn handler_mut(&mut self) -> &mut H {
        unsafe { &mut (*self.state_ptr).handler }
    }

    fn add_child(
        &mut self,
        class_name: PCWSTR,
        text: &str,
        style: WINDOW_STYLE,
        placement: ModalChildPlacement,
        control_id: Option<usize>,
    ) -> Option<HWND> {
        let rc = resolve_child_rect(placement, self.dpi, self.text_scale);
        let text_w = to_wide_null(text);
        let hmenu = match control_id {
            Some(id) => windows::Win32::UI::WindowsAndMessaging::HMENU(id as *mut std::ffi::c_void),
            None => windows::Win32::UI::WindowsAndMessaging::HMENU::default(),
        };
        unsafe {
            let child = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class_name,
                PCWSTR(text_w.as_ptr()),
                style,
                rc.x,
                rc.y,
                rc.w,
                rc.h,
                self.hwnd,
                hmenu,
                self.hinstance,
                None,
            )
            .ok()?;
            let font = (*self.state_ptr).font_guard.0;
            if !font.0.is_null() {
                let _ = SendMessageW(child, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            }
            (*self.state_ptr).children.push((child, placement));
            Some(child)
        }
    }

    fn add_label(
        &mut self,
        text: &str,
        placement: ModalChildPlacement,
        control_id: Option<usize>,
    ) -> Option<HWND> {
        self.add_child(
            w!("STATIC"),
            text,
            WS_CHILD | WS_VISIBLE,
            placement,
            control_id,
        )
    }

    fn add_edit(
        &mut self,
        initial: &str,
        placement: ModalChildPlacement,
        control_id: usize,
        max_chars: usize,
    ) -> Option<HWND> {
        let edit = self.add_child(
            w!("EDIT"),
            initial,
            WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            placement,
            Some(control_id),
        )?;
        unsafe {
            let _ = SendMessageW(edit, EM_SETLIMITTEXT, WPARAM(max_chars), LPARAM(0));
        }
        Some(edit)
    }

    fn add_labeled_edit_pair(&mut self, spec: LabeledEditSpec<'_>) -> Option<HWND> {
        let _ = self.add_label(spec.label_text, spec.label_placement, spec.label_id);
        self.add_edit(
            spec.initial_value,
            spec.edit_placement,
            spec.edit_id,
            spec.max_chars,
        )
    }

    fn add_button(
        &mut self,
        text: &str,
        placement: ModalChildPlacement,
        control_id: usize,
    ) -> Option<HWND> {
        self.add_child(
            w!("BUTTON"),
            text,
            WS_CHILD | WS_VISIBLE | WS_TABSTOP,
            placement,
            Some(control_id),
        )
    }

    fn add_default_button(
        &mut self,
        text: &str,
        placement: ModalChildPlacement,
        control_id: usize,
    ) -> Option<HWND> {
        self.add_child(
            w!("BUTTON"),
            text,
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            placement,
            Some(control_id),
        )
    }
}

struct RenameDialogHandler {
    edit_hwnd: HWND,
}

impl ModalDialogHandler for RenameDialogHandler {
    type Output = RenameResult;

    fn on_command(&mut self, cmd_id: usize) -> ModalAction<Self::Output> {
        match cmd_id {
            MODAL_OK_ID => {
                let text = read_hwnd_text(self.edit_hwnd);
                let res = if text.is_empty() {
                    RenameResult::Reset
                } else {
                    RenameResult::Set(text)
                };
                ModalAction::Finish(Some(res))
            }
            RENAME_RESET_ID => ModalAction::Finish(Some(RenameResult::Reset)),
            _ => ModalAction::Continue,
        }
    }
}

fn prompt_rename_dialog(
    ctx: ModalDialogContext,
    current: &str,
    strings: &RenameDialogStrings,
) -> Option<RenameResult> {
    ModalDialogHost::run(
        ModalFrameSpec {
            ctx,
            class_name: w!("TwinkleTrayRs.RenameDlg"),
            title: &strings.title,
            sizing: ModalSizing::RenameLayout,
        },
        RenameDialogHandler {
            edit_hwnd: HWND::default(),
        },
        |host| {
            let edit = host.add_labeled_edit_pair(LabeledEditSpec {
                label_text: &strings.label,
                label_placement: ModalChildPlacement::Rename(RenameControlSlot::Label),
                label_id: Some(RENAME_LABEL_ID),
                initial_value: current,
                edit_placement: ModalChildPlacement::Rename(RenameControlSlot::Edit),
                edit_id: RENAME_EDIT_ID,
                max_chars: MODAL_RENAME_MAX_CHARS,
            })?;
            host.handler_mut().edit_hwnd = edit;
            let _ = host.add_button(
                &strings.reset,
                ModalChildPlacement::Rename(RenameControlSlot::ResetBtn),
                RENAME_RESET_ID,
            );
            let _ = host.add_button(
                &strings.cancel,
                ModalChildPlacement::Rename(RenameControlSlot::CancelBtn),
                MODAL_CANCEL_ID,
            );
            let _ = host.add_default_button(
                &strings.ok,
                ModalChildPlacement::Rename(RenameControlSlot::OkBtn),
                MODAL_OK_ID,
            );
            Some(edit)
        },
    )
}

struct CoordsDialogHandler {
    lat_edit: HWND,
    lon_edit: HWND,
    hint_label: HWND,
}

impl ModalDialogHandler for CoordsDialogHandler {
    type Output = (f64, f64);

    fn on_command(&mut self, cmd_id: usize) -> ModalAction<Self::Output> {
        match cmd_id {
            MODAL_OK_ID => {
                let lat_s = read_hwnd_text(self.lat_edit);
                let lon_s = read_hwnd_text(self.lon_edit);
                match parse_solar_coordinates(&lat_s, &lon_s) {
                    Ok(coords) => ModalAction::Finish(Some(coords)),
                    Err((field, err)) => {
                        let failing = match field {
                            SolarCoordField::Latitude => self.lat_edit,
                            SolarCoordField::Longitude => self.lon_edit,
                        };
                        report_modal_error(self.hint_label, failing, err);
                        ModalAction::Continue
                    }
                }
            }
            MODAL_GET_LOC_ID => {
                match query_windows_location() {
                    Some((lat, lon)) => {
                        set_hwnd_text(self.lat_edit, &format!("{lat:.4}"));
                        set_hwnd_text(self.lon_edit, &format!("{lon:.4}"));
                        announce_modal_status(self.hint_label, "Location detected from Windows.");
                    }
                    None => {
                        announce_modal_status(
                            self.hint_label,
                            "Windows location unavailable. Enter decimal coordinates.",
                        );
                    }
                }
                ModalAction::Continue
            }
            _ => ModalAction::Continue,
        }
    }
}

fn prompt_coordinates_dialog(
    ctx: ModalDialogContext,
    lat: f64,
    lon: f64,
    strings: &CoordsDialogStrings,
) -> Option<(f64, f64)> {
    ModalDialogHost::run(
        ModalFrameSpec {
            ctx,
            class_name: w!("TwinkleTrayRs.CoordsDlg"),
            title: &strings.title,
            sizing: ModalSizing::Dip {
                client_w: 340.0,
                client_h: 190.0,
            },
        },
        CoordsDialogHandler {
            lat_edit: HWND::default(),
            lon_edit: HWND::default(),
            hint_label: HWND::default(),
        },
        |host| {
            let lat_init = format!("{lat:.4}");
            let lat_edit = host.add_labeled_edit_pair(LabeledEditSpec {
                label_text: &strings.latitude,
                label_placement: ModalChildPlacement::dip(14.0, 14.0, 148.0, 18.0),
                label_id: None,
                initial_value: &lat_init,
                edit_placement: ModalChildPlacement::dip(14.0, 36.0, 148.0, 26.0),
                edit_id: MODAL_EDIT1_ID,
                max_chars: MODAL_COORDS_MAX_CHARS,
            })?;
            let lon_init = format!("{lon:.4}");
            let lon_edit = host.add_labeled_edit_pair(LabeledEditSpec {
                label_text: &strings.longitude,
                label_placement: ModalChildPlacement::dip(178.0, 14.0, 148.0, 18.0),
                label_id: None,
                initial_value: &lon_init,
                edit_placement: ModalChildPlacement::dip(178.0, 36.0, 148.0, 26.0),
                edit_id: MODAL_EDIT2_ID,
                max_chars: MODAL_COORDS_MAX_CHARS,
            })?;
            let hint_label = host
                .add_label(
                    "Range: Lat -90..90, Lon -180..180",
                    ModalChildPlacement::dip(14.0, 72.0, 312.0, 34.0),
                    Some(MODAL_HINT_ID),
                )
                .unwrap_or_default();
            {
                let h = host.handler_mut();
                h.lat_edit = lat_edit;
                h.lon_edit = lon_edit;
                h.hint_label = hint_label;
            }
            let _ = host.add_button(
                &strings.get_location,
                ModalChildPlacement::dip(14.0, 114.0, 150.0, 26.0),
                MODAL_GET_LOC_ID,
            );
            let _ = host.add_button(
                &strings.cancel,
                ModalChildPlacement::dip(164.0, 150.0, 76.0, 28.0),
                MODAL_CANCEL_ID,
            );
            let _ = host.add_default_button(
                &strings.save,
                ModalChildPlacement::dip(250.0, 150.0, 76.0, 28.0),
                MODAL_OK_ID,
            );
            Some(lat_edit)
        },
    )
}

struct TimeDialogHandler {
    edit: HWND,
    hint_label: HWND,
}

impl ModalDialogHandler for TimeDialogHandler {
    type Output = String;

    fn on_command(&mut self, cmd_id: usize) -> ModalAction<Self::Output> {
        match cmd_id {
            MODAL_OK_ID => {
                let text = read_hwnd_text(self.edit);
                match parse_exact_24h_time(&text) {
                    Ok(valid) => ModalAction::Finish(Some(valid)),
                    Err(err) => {
                        report_modal_error(self.hint_label, self.edit, err);
                        ModalAction::Continue
                    }
                }
            }
            _ => ModalAction::Continue,
        }
    }
}

fn prompt_time_dialog(
    ctx: ModalDialogContext,
    current_time: &str,
    title: &str,
    save_lbl: &str,
    cancel_lbl: &str,
) -> Option<String> {
    ModalDialogHost::run(
        ModalFrameSpec {
            ctx,
            class_name: w!("TwinkleTrayRs.TimeDlg"),
            title,
            sizing: ModalSizing::Dip {
                client_w: 300.0,
                client_h: 148.0,
            },
        },
        TimeDialogHandler {
            edit: HWND::default(),
            hint_label: HWND::default(),
        },
        |host| {
            let edit = host.add_labeled_edit_pair(LabeledEditSpec {
                label_text: "24-hour time (HH:MM):",
                label_placement: ModalChildPlacement::dip(14.0, 14.0, 272.0, 18.0),
                label_id: None,
                initial_value: current_time,
                edit_placement: ModalChildPlacement::dip(14.0, 36.0, 272.0, 26.0),
                edit_id: MODAL_EDIT1_ID,
                max_chars: MODAL_TIME_MAX_CHARS,
            })?;
            let hint_label = host
                .add_label(
                    "Example: 07:30 or 21:45",
                    ModalChildPlacement::dip(14.0, 68.0, 272.0, 30.0),
                    Some(MODAL_HINT_ID),
                )
                .unwrap_or_default();
            {
                let h = host.handler_mut();
                h.edit = edit;
                h.hint_label = hint_label;
            }
            let _ = host.add_button(
                cancel_lbl,
                ModalChildPlacement::dip(124.0, 108.0, 76.0, 28.0),
                MODAL_CANCEL_ID,
            );
            let _ = host.add_default_button(
                save_lbl,
                ModalChildPlacement::dip(210.0, 108.0, 76.0, 28.0),
                MODAL_OK_ID,
            );
            Some(edit)
        },
    )
}

struct VcpDialogHandler {
    code_edit: HWND,
    val_edit: HWND,
    hint_label: HWND,
    allow_arbitrary_vcp: bool,
}

impl ModalDialogHandler for VcpDialogHandler {
    type Output = (u8, u16);

    fn on_command(&mut self, cmd_id: usize) -> ModalAction<Self::Output> {
        match cmd_id {
            MODAL_OK_ID => {
                let code_s = read_hwnd_text(self.code_edit);
                let val_s = read_hwnd_text(self.val_edit);
                match parse_vcp_code_value(&code_s, &val_s, self.allow_arbitrary_vcp) {
                    Ok(pair) => ModalAction::Finish(Some(pair)),
                    Err((field, err)) => {
                        let failing = match field {
                            VcpField::Code => self.code_edit,
                            VcpField::Value => self.val_edit,
                        };
                        report_modal_error(self.hint_label, failing, err);
                        ModalAction::Continue
                    }
                }
            }
            _ => ModalAction::Continue,
        }
    }
}

fn prompt_vcp_dialog(
    ctx: ModalDialogContext,
    current_code: u8,
    current_value: u16,
    allow_arbitrary_vcp: bool,
    strings: &VcpDialogStrings,
) -> Option<(u8, u16)> {
    ModalDialogHost::run(
        ModalFrameSpec {
            ctx,
            class_name: w!("TwinkleTrayRs.VcpDlg"),
            title: &strings.title,
            sizing: ModalSizing::Dip {
                client_w: 320.0,
                client_h: 154.0,
            },
        },
        VcpDialogHandler {
            code_edit: HWND::default(),
            val_edit: HWND::default(),
            hint_label: HWND::default(),
            allow_arbitrary_vcp,
        },
        |host| {
            let code_init = format!("0x{current_code:02X}");
            let code_edit = host.add_labeled_edit_pair(LabeledEditSpec {
                label_text: "VCP Code (hex):",
                label_placement: ModalChildPlacement::dip(14.0, 14.0, 138.0, 18.0),
                label_id: None,
                initial_value: &code_init,
                edit_placement: ModalChildPlacement::dip(14.0, 36.0, 138.0, 26.0),
                edit_id: MODAL_EDIT1_ID,
                max_chars: MODAL_VCP_MAX_CHARS,
            })?;
            let val_init = current_value.to_string();
            let val_edit = host.add_labeled_edit_pair(LabeledEditSpec {
                label_text: "Value:",
                label_placement: ModalChildPlacement::dip(168.0, 14.0, 138.0, 18.0),
                label_id: None,
                initial_value: &val_init,
                edit_placement: ModalChildPlacement::dip(168.0, 36.0, 138.0, 26.0),
                edit_id: MODAL_EDIT2_ID,
                max_chars: MODAL_VCP_MAX_CHARS,
            })?;
            let hint_label = host
                .add_label(
                    "Example: Code 0x12 (Contrast), Value 50",
                    ModalChildPlacement::dip(14.0, 70.0, 292.0, 32.0),
                    Some(MODAL_HINT_ID),
                )
                .unwrap_or_default();
            {
                let h = host.handler_mut();
                h.code_edit = code_edit;
                h.val_edit = val_edit;
                h.hint_label = hint_label;
            }
            let _ = host.add_button(
                &strings.cancel,
                ModalChildPlacement::dip(144.0, 112.0, 76.0, 28.0),
                MODAL_CANCEL_ID,
            );
            let _ = host.add_default_button(
                &strings.save,
                ModalChildPlacement::dip(230.0, 112.0, 76.0, 28.0),
                MODAL_OK_ID,
            );
            Some(code_edit)
        },
    )
}

fn window_dpi(hwnd: HWND) -> f32 {
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        if dpi == 0 {
            96.0
        } else {
            dpi as f32
        }
    }
}

fn mouse_dip(hwnd: HWND, lparam: LPARAM) -> (f32, f32) {
    let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
    let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    let scale = window_dpi(hwnd) / 96.0;
    (x_px / scale, y_px / scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_monitors() -> Vec<MonitorInfo> {
        MonitorInfo::mock_monitors()
    }

    #[test]
    fn resolve_brightness_route_prefers_sdr_and_gamma_over_disabled_ddc() {
        let mut m = sample_monitors()[1].clone();
        m.disabled = true;
        let mut settings = AppSettings::default();
        settings.disabled_ddc_displays.push(m.key.clone());

        assert_eq!(
            resolve_brightness_route(&m, &settings, 60),
            BrightnessRoute::Blocked
        );

        settings.gamma_as_main_slider.push(m.key.clone());
        assert_eq!(
            resolve_brightness_route(&m, &settings, 60),
            BrightnessRoute::Gamma(60)
        );

        settings.sdr_as_main_slider.push(m.key.clone());
        // SDR main slider is gated on active HDR; non-HDR falls back to Gamma.
        m.is_hdr = false;
        assert_eq!(
            resolve_brightness_route(&m, &settings, 60),
            BrightnessRoute::Gamma(60)
        );

        m.is_hdr = true;
        assert_eq!(
            resolve_brightness_route(&m, &settings, 60),
            BrightnessRoute::Sdr(60)
        );
    }

    #[test]
    fn resolve_brightness_route_normal_and_extended_minimum() {
        let m = sample_monitors()[0].clone();
        let mut settings = AppSettings::default();
        assert_eq!(
            resolve_brightness_route(&m, &settings, 75),
            BrightnessRoute::Hardware {
                hw: 75,
                gamma: None
            }
        );

        settings.extend_minimum_displays.push(m.key.clone());
        let route = resolve_brightness_route(&m, &settings, 20);
        assert!(matches!(
            route,
            BrightnessRoute::Hardware { gamma: Some(_), .. }
        ));
    }

    #[test]
    fn filter_visible_monitor_indices_hides_internal_when_lid_closed() {
        let monitors = sample_monitors();
        let mut settings = AppSettings {
            hide_closed_lid: true,
            ..Default::default()
        };
        let open = filter_visible_monitor_indices(&monitors, &settings, false);
        assert_eq!(open.len(), monitors.len());

        let closed = filter_visible_monitor_indices(&monitors, &settings, true);
        assert_eq!(closed.len(), monitors.len() - 1);
        for idx in closed {
            assert!(!monitors[idx].is_internal);
        }

        settings.hide_closed_lid = false;
        assert_eq!(
            filter_visible_monitor_indices(&monitors, &settings, true).len(),
            monitors.len()
        );
    }

    #[test]
    fn sanitize_user_error_hides_raw_hresults() {
        let msg = sanitize_user_error("ddc_error", "HRESULT 0x80070005 access denied");
        assert!(!msg.contains("0x80070005"));
        assert!(msg.contains("Retry"));
    }

    #[test]
    fn memory_timer_only_arms_when_settings_visible_on_about_tab() {
        for tab in SettingsTab::ALL {
            assert!(!should_arm_memory_timer(false, tab));
            assert_eq!(
                should_arm_memory_timer(true, tab),
                tab == SettingsTab::About
            );
        }
    }

    #[test]
    fn render_target_type_candidates_match_mode_with_software_fallback() {
        assert_eq!(
            render_target_type_candidates(false),
            &[D2D1_RENDER_TARGET_TYPE_SOFTWARE]
        );
        assert_eq!(
            render_target_type_candidates(true),
            &[
                D2D1_RENDER_TARGET_TYPE_DEFAULT,
                D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            ]
        );
    }

    #[test]
    fn rename_dialog_layout_scales_without_overlap_across_dpis() {
        for dpi in [96.0_f32, 120.0, 144.0, 192.0] {
            let l = compute_rename_dialog_layout(dpi, 1.0);
            let scale = dpi / 96.0;
            let min_target = (24.0 * scale).floor() as i32;
            assert!(
                l.font_height < 0,
                "font_height must be negative at {dpi} DPI"
            );
            let rects = [l.label, l.edit, l.reset_btn, l.cancel_btn, l.ok_btn];
            for r in rects {
                assert!(
                    r.x >= 0 && r.y >= 0,
                    "rect out of top/left bounds at {dpi} DPI"
                );
                assert!(
                    r.x + r.w <= l.client_w && r.y + r.h <= l.client_h,
                    "rect exceeds client area at {dpi} DPI"
                );
            }
            for interactive in [l.edit, l.reset_btn, l.cancel_btn, l.ok_btn] {
                assert!(
                    interactive.h >= min_target && interactive.w >= min_target,
                    "interactive control smaller than 24 DIP at {dpi} DPI"
                );
            }
            // No vertical overlap between label, edit, and button row.
            assert!(l.label.y + l.label.h < l.edit.y);
            assert!(l.edit.y + l.edit.h < l.reset_btn.y);
            // No horizontal overlap between Reset, Cancel, OK.
            assert!(l.reset_btn.x + l.reset_btn.w < l.cancel_btn.x);
            assert!(l.cancel_btn.x + l.cancel_btn.w < l.ok_btn.x);
        }
    }

    #[test]
    fn rename_dialog_strings_localize_from_catalog() {
        let en = Catalog::load("en");
        let en_strings = build_rename_dialog_strings(&en);
        assert!(!en_strings.title.is_empty());
        assert!(!en_strings.label.is_empty());
        assert_eq!(en_strings.ok, "OK");
        assert_eq!(en_strings.cancel, "Cancel");
        assert!(!en_strings.reset.is_empty());

        let he = Catalog::load("he");
        let he_strings = build_rename_dialog_strings(&he);
        assert_ne!(he_strings.ok, en_strings.ok);
        assert_ne!(he_strings.cancel, en_strings.cancel);
    }

    #[test]
    fn should_show_intro_on_startup_respects_flag_and_cli_options() {
        let mut settings = AppSettings::default();
        assert!(!settings.intro_shown);

        let make_opts = || LaunchOptions {
            mock_mode: false,
            show_on_start: false,
            open_settings: false,
            open_intro: false,
            theme_override: None,
            udp_mode: false,
            initial_cli: None,
        };
        // First run with no competing flags -> show intro.
        assert!(should_show_intro_on_startup(&settings, &make_opts()));

        // Explicit --intro shows even when intro_shown is true.
        settings.intro_shown = true;
        assert!(!should_show_intro_on_startup(&settings, &make_opts()));
        assert!(should_show_intro_on_startup(
            &settings,
            &LaunchOptions {
                open_intro: true,
                ..make_opts()
            }
        ));

        // Competing panel/settings/CLI action flags suppress automatic first-run intro.
        settings.intro_shown = false;
        assert!(!should_show_intro_on_startup(
            &settings,
            &LaunchOptions {
                show_on_start: true,
                ..make_opts()
            }
        ));
        assert!(!should_show_intro_on_startup(
            &settings,
            &LaunchOptions {
                open_settings: true,
                ..make_opts()
            }
        ));
        assert!(!should_show_intro_on_startup(
            &settings,
            &LaunchOptions {
                initial_cli: Some(tt_platform::CliArgs::default()),
                ..make_opts()
            }
        ));
    }

    #[test]
    fn build_panel_strings_populates_intro_and_empty_state_keys() {
        let en = Catalog::load("en");
        let s = build_panel_strings(&en);
        assert!(s.intro_title.contains("Twinkle Tray"));
        assert!(!s.intro_instructions.is_empty());
        assert!(!s.intro_diagram_caption.is_empty());
        assert!(!s.intro_open_panel_label.is_empty());
        assert!(!s.intro_got_it_label.is_empty());
        assert!(!s.no_monitors.is_empty());
        assert!(s.no_compatible_displays.contains("DDC/CI"));
        assert!(!s.empty_ddc_osd_hint.is_empty());
        assert!(!s.empty_all_hidden.is_empty());
        assert!(!s.empty_open_settings_label.is_empty());
        assert!(!s.troubleshooting_link_label.is_empty());
        assert!(!s.about_show_intro_label.is_empty());
        assert!(!s.hotkeys_break_linked_label.is_empty());
    }

    #[test]
    fn compute_overlay_position_centers_horizontally_and_clamps_to_work_top() {
        let work = RECT {
            left: 100,
            top: 40,
            right: 1100,
            bottom: 840,
        };
        // Normal placement near bottom of work area.
        let (x, y) = compute_overlay_position(work, 216, 108, 20);
        assert_eq!(x, 100 + (1000 - 216) / 2);
        assert_eq!(y, 840 - 108 - 20);

        // Tall overlay exceeding work area height clamps cleanly to work.top + gap.
        let (_x2, y2) = compute_overlay_position(work, 216, 900, 20);
        assert_eq!(y2, work.top + 20);
    }

    #[test]
    fn overlay_visibility_filtering_excludes_hidden_and_closed_lid_internal() {
        let mut monitors = MonitorInfo::mock_monitors();
        assert!(monitors.len() >= 2);
        monitors[0].is_internal = true;
        monitors[1].is_internal = false;

        let mut settings = AppSettings {
            hide_closed_lid: true,
            ..Default::default()
        };
        if monitors.len() >= 3 {
            settings.hidden_displays.push(monitors[2].key.clone());
        }

        let vis_indices = filter_visible_monitor_indices(&monitors, &settings, true);
        let vis: Vec<MonitorInfo> = vis_indices
            .into_iter()
            .filter_map(|i| monitors.get(i).cloned())
            .collect();
        assert_eq!(vis.len(), 1);
        assert_eq!(vis[0].id, monitors[1].id);

        let ov_strings = PanelStrings::default();
        let ov_ctx = OverlayA11yContext {
            strings: &ov_strings,
            language_tag: "en",
        };
        let update = build_overlay_tree_update(&vis, &settings, &ov_ctx, 216.0, 52.0, 96.0);
        let status_label = update
            .nodes
            .iter()
            .find(|(id, _)| *id != OVERLAY_ROOT_ID)
            .and_then(|(_, n)| n.label())
            .unwrap_or("");
        assert!(status_label.contains(&monitors[1].name));
        assert!(!status_label.contains(&monitors[0].name));
    }

    #[test]
    fn tray_rate_limiter_bounds_15ms_burst_and_flushes_final_state() {
        let mut limiter = TrayRateLimiter::new();
        let t0 = Instant::now();
        let mut sent = 0usize;
        let mut timers_scheduled = 0usize;

        // Simulate a 1-second VeryFast transition burst (67 ticks at 15ms intervals).
        for step in 0..67u64 {
            let now = t0 + Duration::from_millis(step * 15);
            match limiter.request(now, false) {
                TrayRateAction::SendNow => sent += 1,
                TrayRateAction::ScheduleTimer(ms) => {
                    assert!(ms > 0 && ms <= 200);
                    timers_scheduled += 1;
                }
                TrayRateAction::Defer => {}
            }
        }
        assert!(
            sent <= 5,
            "1-second burst at 15ms must emit <= 5 immediate updates (got {sent})"
        );
        assert!(timers_scheduled >= 1);

        // Final flush via one-shot timer expiration delivers the settled state.
        let end = t0 + Duration::from_millis(1200);
        assert!(limiter.on_timer_fired(end));
        // Second timer fire with no pending update is a no-op.
        assert!(!limiter.on_timer_fired(end + Duration::from_millis(10)));

        // Immediate flush (e.g. slider release or transition completion) always sends immediately.
        assert_eq!(
            limiter.request(end + Duration::from_millis(20), false),
            TrayRateAction::ScheduleTimer(180)
        );
        assert_eq!(
            limiter.request(end + Duration::from_millis(35), true),
            TrayRateAction::SendNow
        );
        // Timer armed flag was cleared by immediate flush.
        assert!(!limiter.on_timer_fired(end + Duration::from_millis(200)));
    }

    #[test]
    fn quarantine_banner_message_resolves_friendly_names_for_multiple_displays() {
        let mut monitors = MonitorInfo::mock_monitors();
        monitors[0].id = r"DISPLAY\DELA1C2\4&1a2b3c4d&0&UID1".to_string();
        monitors[0].key = "DELA1C2_UID1".to_string();
        monitors[0].name = "Dell U2723QE".to_string();
        monitors[1].id = r"DISPLAY\GSM5B7F\4&1a2b3c4d&0&UID2".to_string();
        monitors[1].key = "GSM5B7F_UID2".to_string();
        monitors[1].name = "LG UltraFine".to_string();

        let mut custom_names = std::collections::BTreeMap::new();
        custom_names.insert("DELA1C2_UID1".to_string(), "Studio Left".to_string());

        let single =
            format_quarantine_banner_message(&[monitors[0].id.clone()], &monitors, &custom_names);
        assert!(single.contains("Studio Left"));
        assert!(!single.contains("DELA1C2"));

        let multi = format_quarantine_banner_message(
            &[monitors[0].id.clone(), monitors[1].id.clone()],
            &monitors,
            &custom_names,
        );
        assert!(multi.contains("Studio Left"));
        assert!(multi.contains("LG UltraFine"));
        assert!(!multi.contains("GSM5B7F"));

        let unknown = format_quarantine_banner_message(
            &[r"DISPLAY\UNKNOWN\999".to_string()],
            &monitors,
            &custom_names,
        );
        assert!(unknown.contains("External Display"));
        assert!(!unknown.contains("UNKNOWN"));
    }

    #[test]
    fn all_referenced_ui_i18n_keys_resolve_in_en_catalog() {
        let en = Catalog::load("en");
        for &key in UI_I18N_KEYS {
            let val = en.t(key);
            assert!(
                !val.is_empty() && val != key,
                "missing or empty en.json entry for translation key: {key}"
            );
        }
        // Exercise builders to verify debug_assert! membership for every lookup.
        let panel = build_panel_strings(&en);
        let tray = build_tray_labels(&en);
        let rename = build_rename_dialog_strings(&en);
        assert!(!panel.time_animate_label.contains("LERP"));
        assert_eq!(
            panel.hotkey_press_keys_hint.as_ref(),
            en.t("SETTINGS_HOTKEYS_PRESS_KEYS_HINT")
        );
        assert_eq!(
            panel.all_displays_label.as_ref(),
            en.t("GENERIC_ALL_DISPLAYS")
        );
        assert_eq!(tray.refresh, en.t("GENERIC_REFRESH_DISPLAYS"));
        assert_eq!(rename.reset, en.t("GENERIC_CLEAR"));
    }

    #[test]
    fn light_sensor_polling_clamps_to_safe_minimum() {
        assert_eq!(effective_light_sensor_polling_ms(0), 500);
        assert_eq!(effective_light_sensor_polling_ms(100), 500);
        assert_eq!(effective_light_sensor_polling_ms(500), 500);
        assert_eq!(effective_light_sensor_polling_ms(2000), 2000);
    }

    #[test]
    fn sensor_hysteresis_and_manual_override_pause_and_resume() {
        let t0 = Instant::now();
        let mut last_applied: HashMap<String, u8> = HashMap::new();
        let mut overrides: HashMap<String, ManualSensorOverride> = HashMap::new();

        // First sensor write is allowed.
        assert!(should_apply_sensor_target(
            "m1",
            60,
            Some(200.0),
            t0,
            &last_applied,
            &mut overrides
        ));
        last_applied.insert("m1".into(), 60);

        // Steady lux / 1% jitter suppressed by hysteresis deadband.
        assert!(!should_apply_sensor_target(
            "m1",
            61,
            Some(202.0),
            t0 + Duration::from_secs(2),
            &last_applied,
            &mut overrides
        ));
        // >= 2% change passes hysteresis.
        assert!(should_apply_sensor_target(
            "m1",
            62,
            Some(210.0),
            t0 + Duration::from_secs(4),
            &last_applied,
            &mut overrides
        ));

        // Record manual override at 200 lux.
        overrides.insert(
            "m1".into(),
            ManualSensorOverride {
                lux_at_override: Some(200.0),
                overridden_at: t0,
            },
        );
        // Steady ambient light keeps sensor paused.
        assert!(!should_apply_sensor_target(
            "m1",
            80,
            Some(220.0),
            t0 + Duration::from_secs(30),
            &last_applied,
            &mut overrides
        ));
        assert!(overrides.contains_key("m1"));

        // Significant lux shift (>= 25% of 200 = 50 lux) clears override and resumes.
        assert!(should_apply_sensor_target(
            "m1",
            80,
            Some(260.0),
            t0 + Duration::from_secs(40),
            &last_applied,
            &mut overrides
        ));
        assert!(!overrides.contains_key("m1"));

        // Grace window expiry also clears override even if lux stayed steady.
        overrides.insert(
            "m1".into(),
            ManualSensorOverride {
                lux_at_override: Some(200.0),
                overridden_at: t0,
            },
        );
        assert!(should_apply_sensor_target(
            "m1",
            80,
            Some(200.0),
            t0 + MANUAL_OVERRIDE_GRACE_WINDOW,
            &last_applied,
            &mut overrides
        ));
        assert!(!overrides.contains_key("m1"));
    }

    #[test]
    fn default_hotkeys_preserved_unless_claimed_by_enabled_binding() {
        // Empty list => both defaults active.
        assert_eq!(default_hotkeys_to_register(&[]), (true, true));

        // Unset / empty accelerator binding => both defaults remain active.
        let unset = HotkeyBinding {
            id: "hk_1".into(),
            accelerator: String::new(),
            action: "toggle_panel".into(),
            enabled: true,
            ..Default::default()
        };
        assert_eq!(default_hotkeys_to_register(&[unset]), (true, true));

        // Custom binding on a different combo => both defaults remain active.
        let custom = HotkeyBinding {
            id: "hk_2".into(),
            accelerator: "Ctrl+Alt+T".into(),
            action: "toggle_panel".into(),
            enabled: true,
            ..Default::default()
        };
        assert_eq!(
            default_hotkeys_to_register(std::slice::from_ref(&custom)),
            (true, true)
        );

        // Disabled binding on Ctrl+Alt+Up => default Up still active.
        let disabled_up = HotkeyBinding {
            id: "hk_3".into(),
            accelerator: "Ctrl+Alt+Up".into(),
            action: "toggle_panel".into(),
            enabled: false,
            ..Default::default()
        };
        assert_eq!(
            default_hotkeys_to_register(&[custom.clone(), disabled_up]),
            (true, true)
        );

        // Enabled binding on Ctrl+Alt+Up => only default Down remains active.
        let enabled_up = HotkeyBinding {
            id: "hk_4".into(),
            accelerator: "Ctrl+Alt+Up".into(),
            action: "toggle_panel".into(),
            enabled: true,
            ..Default::default()
        };
        assert_eq!(
            default_hotkeys_to_register(&[custom, enabled_up]),
            (false, true)
        );
    }

    #[test]
    fn autolaunch_reconcile_decision_detects_missing_and_stale_paths() {
        let expected = "\"C:\\Apps\\TwinkleTray\\twinkle-tray.exe\"";
        assert_eq!(
            decide_autolaunch_reconcile(None, expected),
            AutolaunchReconcileAction::SyncDisabled
        );
        assert_eq!(
            decide_autolaunch_reconcile(Some(expected), expected),
            AutolaunchReconcileAction::UpToDate
        );
        assert_eq!(
            decide_autolaunch_reconcile(
                Some("\"c:\\apps\\twinkletray\\twinkle-tray.exe\""),
                expected
            ),
            AutolaunchReconcileAction::UpToDate
        );
        assert_eq!(
            decide_autolaunch_reconcile(Some("\"D:\\OldPath\\twinkle-tray.exe\""), expected),
            AutolaunchReconcileAction::RefreshPath
        );
    }

    #[test]
    fn post_d2d_end_draw_action_validates_on_success_and_invalidates_on_error() {
        assert_eq!(
            post_d2d_end_draw_action(true),
            D2dPostDrawAction::ValidateClientRegion
        );
        assert_eq!(
            post_d2d_end_draw_action(false),
            D2dPostDrawAction::ResetAndInvalidate
        );
    }

    #[test]
    fn should_sync_a11y_gates_on_window_visibility() {
        assert!(!should_sync_a11y(false));
        assert!(should_sync_a11y(true));
    }

    #[test]
    fn slider_arrow_delta_swaps_left_right_in_rtl() {
        assert_eq!(slider_arrow_delta(VK_LEFT.0, 5, false), Some(-5));
        assert_eq!(slider_arrow_delta(VK_RIGHT.0, 5, false), Some(5));
        assert_eq!(slider_arrow_delta(VK_LEFT.0, 5, true), Some(5));
        assert_eq!(slider_arrow_delta(VK_RIGHT.0, 5, true), Some(-5));
        assert_eq!(slider_arrow_delta(VK_UP.0, 5, true), Some(5));
        assert_eq!(slider_arrow_delta(VK_DOWN.0, 5, true), Some(-5));
    }

    #[test]
    fn rename_dialog_layout_scales_with_text_scale() {
        let l1 = compute_rename_dialog_layout(96.0, 1.0);
        let l2 = compute_rename_dialog_layout(96.0, 2.25);
        assert!(l2.client_w > l1.client_w);
        assert!(l2.client_h > l1.client_h);
        assert!(l2.ok_btn.h >= 24 && l2.edit.h >= 24);
    }

    #[test]
    fn spinbutton_set_value_updates_and_clamps_settings() {
        let monitors = MonitorInfo::mock_monitors();
        let mut settings = AppSettings {
            adjustment_times: vec![AdjustmentTimeRule {
                time: "08:00".into(),
                brightness: 80,
                enabled: true,
                ..Default::default()
            }],
            hotkeys: vec![HotkeyBinding {
                id: "hk_1".into(),
                name: "Preset".into(),
                action: "set_brightness".into(),
                brightness_value: 50,
                enabled: true,
                ..Default::default()
            }],
            ..Default::default()
        };

        assert!(apply_spinbutton_value_to_settings(
            &mut settings,
            &monitors,
            SettingsHit::ScrollMinus,
            15.0
        ));
        assert_eq!(settings.scroll_amount, 15);

        assert!(apply_spinbutton_value_to_settings(
            &mut settings,
            &monitors,
            SettingsHit::OverlayTimeoutMinus,
            3400.0
        ));
        assert_eq!(settings.overlay_timeout_ms, 3500);

        assert!(apply_spinbutton_value_to_settings(
            &mut settings,
            &monitors,
            SettingsHit::MonitorMinMinus(0),
            20.0
        ));
        assert!(apply_spinbutton_value_to_settings(
            &mut settings,
            &monitors,
            SettingsHit::MonitorMaxMinus(0),
            85.0
        ));
        assert_eq!(resolve_remap(&settings, &monitors[0]), (20, 85));

        assert!(apply_spinbutton_value_to_settings(
            &mut settings,
            &monitors,
            SettingsHit::TimeRuleTimeMinus(0),
            1110.0
        ));
        assert_eq!(settings.adjustment_times[0].time, "18:30");

        assert!(apply_spinbutton_value_to_settings(
            &mut settings,
            &monitors,
            SettingsHit::TimeRuleBrightMinus(0),
            42.0
        ));
        assert_eq!(settings.adjustment_times[0].brightness, 42);

        assert!(apply_spinbutton_value_to_settings(
            &mut settings,
            &monitors,
            SettingsHit::SunCalcLatMinus,
            48.5
        ));
        assert!(apply_spinbutton_value_to_settings(
            &mut settings,
            &monitors,
            SettingsHit::SunCalcLonMinus,
            2.3
        ));
        assert!((settings.suncalc_lat - 48.5).abs() < 1e-6);
        assert!((settings.suncalc_lon - 2.3).abs() < 1e-6);

        assert!(apply_spinbutton_value_to_settings(
            &mut settings,
            &monitors,
            SettingsHit::HotkeyPresetMinus(0),
            65.0
        ));
        assert_eq!(settings.hotkeys[0].brightness_value, 65);

        assert!(apply_spinbutton_value_to_settings(
            &mut settings,
            &monitors,
            SettingsHit::HotkeyStepMinus,
            12.0
        ));
        assert_eq!(settings.hotkey_percent, 12);

        assert!(apply_spinbutton_value_to_settings(
            &mut settings,
            &monitors,
            SettingsHit::SensorMaxLuxMinus,
            1200.0
        ));
        assert!(apply_spinbutton_value_to_settings(
            &mut settings,
            &monitors,
            SettingsHit::SensorMinLuxMinus,
            100.0
        ));
        assert!(apply_spinbutton_value_to_settings(
            &mut settings,
            &monitors,
            SettingsHit::SensorMaxBrightMinus,
            90.0
        ));
        assert!(apply_spinbutton_value_to_settings(
            &mut settings,
            &monitors,
            SettingsHit::SensorMinBrightMinus,
            15.0
        ));
        assert_eq!(settings.light_sensor.min_lux, 100.0);
        assert_eq!(settings.light_sensor.max_lux, 1200.0);
        assert_eq!(settings.light_sensor.min_brightness, 15);
        assert_eq!(settings.light_sensor.max_brightness, 90);
    }

    #[test]
    fn parse_solar_coordinates_validates_decimal_ranges() {
        let (lat, lon) = parse_solar_coordinates("37.7749", "-122.4194").unwrap();
        assert!((lat - 37.7749).abs() < 1e-6);
        assert!((lon + 122.4194).abs() < 1e-6);

        assert!(parse_solar_coordinates("-90", "180").is_ok());
        assert!(parse_solar_coordinates("90", "-180").is_ok());

        let (field, msg) = parse_solar_coordinates("90.1", "0").unwrap_err();
        assert_eq!(field, SolarCoordField::Latitude);
        assert!(msg.contains("Latitude"));

        let (field, msg) = parse_solar_coordinates("0", "-180.5").unwrap_err();
        assert_eq!(field, SolarCoordField::Longitude);
        assert!(msg.contains("Longitude"));

        let (field, _) = parse_solar_coordinates("NaN", "0").unwrap_err();
        assert_eq!(field, SolarCoordField::Latitude);

        let (field, _) = parse_solar_coordinates("0", "NaN").unwrap_err();
        assert_eq!(field, SolarCoordField::Longitude);

        let (field, _) = parse_solar_coordinates("abc", "12").unwrap_err();
        assert_eq!(field, SolarCoordField::Latitude);

        let (field, _) = parse_solar_coordinates("12", "xyz").unwrap_err();
        assert_eq!(field, SolarCoordField::Longitude);
    }

    #[test]
    fn parse_exact_24h_time_validates_hh_mm() {
        assert_eq!(parse_exact_24h_time("00:00").unwrap(), "00:00");
        assert_eq!(parse_exact_24h_time("7:5").unwrap(), "07:05");
        assert_eq!(parse_exact_24h_time("23:59").unwrap(), "23:59");
        assert!(parse_exact_24h_time("24:00").unwrap_err().contains("00:00"));
        assert!(parse_exact_24h_time("12:60").unwrap_err().contains("00:00"));
        assert!(parse_exact_24h_time("12").unwrap_err().contains("HH:MM"));
        assert!(parse_exact_24h_time("ab:cd").unwrap_err().contains("HH:MM"));
    }

    #[test]
    fn parse_vcp_code_value_respects_allowlist_and_hex_formats() {
        assert_eq!(
            parse_vcp_code_value("0x12", "75", false).unwrap(),
            (0x12, 75)
        );
        assert_eq!(parse_vcp_code_value("16", "0x32", false).unwrap(), (16, 50));
        // Factory reset VCP 0x04 is blocked when allow_arbitrary_vcp is false
        let (field, msg) = parse_vcp_code_value("0x04", "1", false).unwrap_err();
        assert_eq!(field, VcpField::Code);
        assert!(msg.contains("blocked"));

        assert_eq!(parse_vcp_code_value("0x04", "1", true).unwrap(), (0x04, 1));

        let (field, _) = parse_vcp_code_value("nothex", "10", false).unwrap_err();
        assert_eq!(field, VcpField::Code);

        let (field, _) = parse_vcp_code_value("0xZZ", "10", false).unwrap_err();
        assert_eq!(field, VcpField::Code);

        let (field, msg) = parse_vcp_code_value("0x12", "-5", false).unwrap_err();
        assert_eq!(field, VcpField::Value);
        assert!(msg.contains("0–65535"));

        let (field, _) = parse_vcp_code_value("0x12", "0xZZZZ", false).unwrap_err();
        assert_eq!(field, VcpField::Value);
    }

    #[test]
    fn modal_text_limit_constants_fit_within_read_buffer() {
        assert_eq!(MODAL_RENAME_MAX_CHARS, 128);
        assert_eq!(MODAL_COORDS_MAX_CHARS, 32);
        assert_eq!(MODAL_TIME_MAX_CHARS, 32);
        assert_eq!(MODAL_VCP_MAX_CHARS, 32);
        const {
            assert!(MODAL_RENAME_MAX_CHARS < MODAL_TEXT_BUF_LEN);
            assert!(MODAL_COORDS_MAX_CHARS < MODAL_TEXT_BUF_LEN);
            assert!(MODAL_TIME_MAX_CHARS < MODAL_TEXT_BUF_LEN);
            assert!(MODAL_VCP_MAX_CHARS < MODAL_TEXT_BUF_LEN);
        }
    }

    #[test]
    fn modal_dip_layout_scales_without_overlap_across_dpis() {
        for dpi in [96.0_f32, 144.0, 192.0] {
            let (cw, ch, font_h) = compute_modal_metrics(
                ModalSizing::Dip {
                    client_w: 340.0,
                    client_h: 190.0,
                },
                dpi,
                1.0,
            );
            assert!(font_h < 0, "font_h must be negative at {dpi} DPI");
            let lat_lbl =
                resolve_child_rect(ModalChildPlacement::dip(14.0, 14.0, 148.0, 18.0), dpi, 1.0);
            let lon_lbl =
                resolve_child_rect(ModalChildPlacement::dip(178.0, 14.0, 148.0, 18.0), dpi, 1.0);
            let lat_edit =
                resolve_child_rect(ModalChildPlacement::dip(14.0, 36.0, 148.0, 26.0), dpi, 1.0);
            let lon_edit =
                resolve_child_rect(ModalChildPlacement::dip(178.0, 36.0, 148.0, 26.0), dpi, 1.0);
            let save_btn =
                resolve_child_rect(ModalChildPlacement::dip(250.0, 150.0, 76.0, 28.0), dpi, 1.0);
            for rc in [lat_lbl, lon_lbl, lat_edit, lon_edit, save_btn] {
                assert!(rc.x >= 0 && rc.y >= 0);
                assert!(rc.x + rc.w <= cw && rc.y + rc.h <= ch);
            }
            assert!(lat_lbl.x + lat_lbl.w < lon_lbl.x);
            assert!(lat_lbl.y + lat_lbl.h < lat_edit.y);
            assert!(lat_edit.x + lat_edit.w < lon_edit.x);
            assert!(lon_edit.y + lon_edit.h < save_btn.y);
        }

        let (cw_100, ch_100, fh_100) = compute_modal_metrics(
            ModalSizing::Dip {
                client_w: 340.0,
                client_h: 190.0,
            },
            96.0,
            1.0,
        );
        let (cw_150, ch_150, fh_150) = compute_modal_metrics(
            ModalSizing::Dip {
                client_w: 340.0,
                client_h: 190.0,
            },
            144.0,
            1.0,
        );
        let (cw_200, ch_200, fh_200) = compute_modal_metrics(
            ModalSizing::Dip {
                client_w: 340.0,
                client_h: 190.0,
            },
            192.0,
            1.0,
        );
        assert!(cw_150 > cw_100 && cw_200 > cw_150);
        assert!(ch_150 > ch_100 && ch_200 > ch_150);
        assert!(fh_150 < fh_100 && fh_200 < fh_150);
    }

    #[test]
    fn palette_to_gdi_colorref_maps_dark_light_and_high_contrast() {
        // Verify BGR packing in GDI COLORREF (0x00BBGGRR).
        let c = d2d_color_to_colorref(D2D1_COLOR_F {
            r: 0x12 as f32 / 255.0,
            g: 0x34 as f32 / 255.0,
            b: 0x56 as f32 / 255.0,
            a: 1.0,
        });
        assert_eq!(c, COLORREF(0x0056_3412));

        let dark = build_palette(true, (0x00, 0x78, 0xD4));
        let dark_gdi = ModalGdiColors::from_palette(&dark);
        assert_eq!(dark_gdi.dialog_bg, COLORREF(0x0024_2424));
        assert_eq!(dark_gdi.text_fg, COLORREF(0x00FF_FFFF));
        assert_ne!(dark_gdi.dialog_bg, dark_gdi.text_fg);

        let light = build_palette(false, (0x00, 0x78, 0xD4));
        let light_gdi = ModalGdiColors::from_palette(&light);
        assert_eq!(light_gdi.dialog_bg, COLORREF(0x00F2_F2F2));
        assert_eq!(light_gdi.text_fg, COLORREF(0x001A_1A1A));
        assert_ne!(light_gdi.dialog_bg, light_gdi.text_fg);

        let mut hc = build_palette(true, (0x00, 0x78, 0xD4));
        hc.is_high_contrast = true;
        hc.window_bg_solid = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        hc.text_primary = D2D1_COLOR_F {
            r: 1.0,
            g: 1.0,
            b: 0.0,
            a: 1.0,
        };
        hc.button_bg = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        hc.button_border = D2D1_COLOR_F {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        };
        let hc_gdi = ModalGdiColors::from_palette(&hc);
        assert_eq!(hc_gdi.dialog_bg, COLORREF(0x0000_0000));
        assert_eq!(hc_gdi.edit_bg, COLORREF(0x0000_0000));
        assert_eq!(hc_gdi.text_fg, COLORREF(0x0000_FFFF));
        assert_eq!(hc_gdi.btn_fg, COLORREF(0x00FF_FFFF));
    }

    #[test]
    fn match_monitor_by_gdi_name_matches_case_insensitively() {
        let monitors = MonitorInfo::mock_monitors();
        assert_eq!(
            match_monitor_by_gdi_name(&monitors, "\\\\.\\display1"),
            Some(0)
        );
        assert_eq!(
            match_monitor_by_gdi_name(&monitors, "\\\\.\\DISPLAY2"),
            Some(1)
        );
        assert_eq!(
            match_monitor_by_gdi_name(&monitors, "\\\\.\\DISPLAY9"),
            None
        );
    }

    #[test]
    fn should_suppress_overlay_when_disabled_or_fullscreen() {
        assert!(!should_suppress_overlay(false, false));
        assert!(should_suppress_overlay(true, false));
        assert!(should_suppress_overlay(false, true));
        assert!(should_suppress_overlay(true, true));
    }

    #[test]
    fn step_input_code_cycles_common_inputs() {
        let first = COMMON_INPUT_CODES[0];
        let second = COMMON_INPUT_CODES[1];
        let last = *COMMON_INPUT_CODES.last().unwrap();
        assert_eq!(step_input_code(first, 1), second);
        assert_eq!(step_input_code(first, -1), last);
        assert_eq!(step_input_code(last, 1), first);
    }

    #[test]
    fn apply_spinbutton_updates_new_scheduler_idle_and_vcp_controls() {
        let monitors = MonitorInfo::mock_monitors();
        let mut settings = AppSettings::default();
        settings.adjustment_times.push(AdjustmentTimeRule {
            brightness: 60,
            time: "19:00".to_string(),
            sun_event: Some("sunset".to_string()),
            offset_minutes: 0,
            enabled: true,
            individual_monitors: std::collections::BTreeMap::new(),
        });
        settings.hotkeys.push(HotkeyBinding {
            id: "hk-input".to_string(),
            accelerator: "Ctrl+1".to_string(),
            action: "set_input".to_string(),
            input_code: Some(0x11),
            ..Default::default()
        });
        settings.hotkeys.push(HotkeyBinding {
            id: "hk-vcp".to_string(),
            accelerator: "Ctrl+2".to_string(),
            action: "set_vcp".to_string(),
            vcp_code: Some(0x12),
            vcp_value: Some(50),
            ..Default::default()
        });

        assert!(apply_spinbutton_value_to_settings(
            &mut settings,
            &monitors,
            SettingsHit::TimeRuleTimeMinus(0),
            -30.0
        ));
        assert_eq!(settings.adjustment_times[0].offset_minutes, -30);

        assert!(apply_spinbutton_value_to_settings(
            &mut settings,
            &monitors,
            SettingsHit::TimeRuleMonitorMinus(0, 0),
            35.0
        ));
        assert_eq!(
            settings.adjustment_times[0]
                .individual_monitors
                .get(&monitors[0].key),
            Some(&35)
        );

        assert!(apply_spinbutton_value_to_settings(
            &mut settings,
            &monitors,
            SettingsHit::TimeWakeWindowMinus,
            90.0
        ));
        assert_eq!(settings.wake_catchup_window_minutes, 90);

        assert!(apply_spinbutton_value_to_settings(
            &mut settings,
            &monitors,
            SettingsHit::TimeIdleTimeoutMinus,
            25.0
        ));
        assert_eq!(settings.idle_timeout_minutes, 25);

        assert!(apply_spinbutton_value_to_settings(
            &mut settings,
            &monitors,
            SettingsHit::TimeIdleBrightnessMinus,
            15.0
        ));
        assert_eq!(settings.idle_brightness, 15);

        assert!(apply_spinbutton_value_to_settings(
            &mut settings,
            &monitors,
            SettingsHit::HotkeyPresetMinus(1),
            80.0
        ));
        assert_eq!(settings.hotkeys[1].vcp_value, Some(80));
    }

    #[test]
    fn optimistic_rollback_clears_suppression_and_reverts_monitor_values() {
        let mut monitors = MonitorInfo::mock_monitors();
        monitors[0].brightness = 45;
        monitors[0].contrast = 60;
        monitors[0].volume = 35;
        monitors[0].muted = false;
        monitors[0].power_on = true;
        monitors[0].current_input = Some(0x0F);
        let mon_id = monitors[0].id.clone();

        let mut confirmed = HashMap::new();
        confirmed.insert(
            mon_id.clone(),
            ConfirmedMonitorValues::from_monitor(&monitors[0]),
        );

        // Simulate optimistic UI mutations + active suppression timers.
        monitors[0].brightness = 90;
        monitors[0].contrast = 15;
        monitors[0].volume = 80;
        monitors[0].muted = true;
        monitors[0].power_on = false;
        monitors[0].current_input = Some(0x11);
        let mut last_brightness_target = HashMap::new();
        last_brightness_target.insert(
            (mon_id.clone(), BrightnessChannel::Hardware),
            (Instant::now(), 90),
        );
        let mut last_feature_target = HashMap::new();
        last_feature_target.insert((mon_id.clone(), 0x12), (Instant::now(), 15));
        last_feature_target.insert((mon_id.clone(), 0x62), (Instant::now(), 80));

        assert!(rollback_monitor_state(
            &mon_id,
            &mut monitors,
            &confirmed,
            &mut last_brightness_target,
            &mut last_feature_target,
        ));
        assert!(
            !last_brightness_target.contains_key(&(mon_id.clone(), BrightnessChannel::Hardware))
        );
        assert!(!last_feature_target.contains_key(&(mon_id.clone(), 0x12)));
        assert!(!last_feature_target.contains_key(&(mon_id.clone(), 0x62)));
        assert_eq!(monitors[0].brightness, 45);
        assert_eq!(monitors[0].contrast, 60);
        assert_eq!(monitors[0].volume, 35);
        assert!(!monitors[0].muted);
        assert!(monitors[0].power_on);
        assert_eq!(monitors[0].current_input, Some(0x0F));
    }

    #[test]
    fn unrelated_ipc_error_banner_is_not_overwritten_by_existing_quarantine_file() {
        let root =
            std::env::temp_dir().join(format!("tt_app_banner_isolation_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = StoragePaths::new(root.clone());
        let monitors = MonitorInfo::mock_monitors();
        let custom_names = std::collections::BTreeMap::new();
        let quarantined_id = monitors[0].id.clone();

        // Populate a non-empty quarantine file on disk.
        let q = DdcQuarantine::new(paths.quarantine_file());
        q.add(&quarantined_id, "previous driver crash").unwrap();

        // An unrelated transient DDC error must NOT be rewritten into a quarantine banner.
        let unrelated = build_ipc_error_banner_from_parts(
            "set_brightness_failed",
            "display timed out",
            &paths.quarantine_file(),
            &monitors,
            &custom_names,
        );
        assert!(unrelated.quarantined_monitor_ids.is_empty());
        assert_eq!(unrelated.message, "display timed out");

        // A genuine quarantine error or warning MUST include quarantined_monitor_ids and formatted message.
        let q_err = build_ipc_error_banner_from_parts(
            "ddc_quarantined",
            "display quarantined",
            &paths.quarantine_file(),
            &monitors,
            &custom_names,
        );
        assert_eq!(q_err.quarantined_monitor_ids, vec![quarantined_id.clone()]);
        assert!(q_err.message.contains("paused"));

        let q_warn = build_worker_warning_banner_from_parts(
            "Display was quarantined after crash",
            &paths.quarantine_file(),
            &monitors,
            &custom_names,
        );
        assert_eq!(q_warn.quarantined_monitor_ids, vec![quarantined_id]);

        let non_q_warn = build_worker_warning_banner_from_parts(
            "Multiple displays probed sequentially",
            &paths.quarantine_file(),
            &monitors,
            &custom_names,
        );
        assert!(non_q_warn.quarantined_monitor_ids.is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn slider_keydown_does_not_emit_duplicate_render_panel_action() {
        let actions = panel_slider_keydown_actions(true);
        assert!(
            actions.is_empty(),
            "slider WM_KEYDOWN must rely on coalesced invalidation in apply_slider_change without emitting duplicate DeferredAction::RenderPanel"
        );
    }

    #[test]
    fn should_apply_sdr_change_guards_non_hdr_and_unchanged_drag_values() {
        // Non-HDR monitors are always skipped, even on force_send.
        assert!(!should_apply_sdr_change(false, None, 50, false));
        assert!(!should_apply_sdr_change(false, Some(280.0), 50, true));

        // HDR monitor with uninitialized cached nits (`None`) always applies so first drag initializes.
        assert!(should_apply_sdr_change(true, None, 50, false));
        assert!(should_apply_sdr_change(true, None, 50, true));

        // HDR monitor at 50% (280 nits): unchanged drag (`force_send == false`) is skipped.
        let nits_50 = tt_core::percent_to_sdr_nits(50);
        assert!(!should_apply_sdr_change(true, Some(nits_50), 50, false));
        // Slight float precision drift that rounds to the same integer percentage is also skipped.
        assert!(!should_apply_sdr_change(
            true,
            Some(nits_50 + 0.4),
            50,
            false
        ));

        // `force_send == true` (mouse down/up commit, keyboard step, UIA set) always applies.
        assert!(should_apply_sdr_change(true, Some(nits_50), 50, true));

        // Changed integer percentage applies during drag.
        assert!(should_apply_sdr_change(true, Some(nits_50), 51, false));
        assert!(should_apply_sdr_change(true, Some(nits_50), 49, false));

        // DDC-disabled HDR monitor still supports SDR white level via DisplayConfig
        // (`should_apply_sdr_change` does not gate on `disabled`).
        let mut hdr_disabled = MonitorInfo::mock_monitors()[0].clone();
        hdr_disabled.is_hdr = true;
        hdr_disabled.disabled = true;
        hdr_disabled.sdr_white_level_nits = Some(nits_50);
        assert!(should_apply_sdr_change(
            hdr_disabled.is_hdr,
            hdr_disabled.sdr_white_level_nits,
            60,
            false
        ));
    }

    #[test]
    fn classify_setting_broadcast_filters_and_maps_all_areas_and_fallbacks() {
        // Ignored broadcasts produce an empty mask (no timer, no shell RPC, no repaint).
        assert_eq!(
            classify_setting_broadcast(WM_SETTINGCHANGE, 0, Some("Environment")),
            SettingRefreshMask::NONE
        );
        assert_eq!(
            classify_setting_broadcast(WM_SETTINGCHANGE, 0, Some("Policy")),
            SettingRefreshMask::NONE
        );

        // Theme-only broadcasts.
        let theme_only = SettingRefreshMask {
            theme: true,
            ..SettingRefreshMask::NONE
        };
        assert_eq!(
            classify_setting_broadcast(WM_SETTINGCHANGE, 0, Some("ImmersiveColorSet")),
            theme_only
        );
        assert_eq!(
            classify_setting_broadcast(WM_SETTINGCHANGE, 0, Some("WindowsThemeElement")),
            theme_only
        );
        assert_eq!(
            classify_setting_broadcast(WM_SETTINGCHANGE, SPI_SETHIGHCONTRAST.0 as usize, None),
            theme_only
        );
        assert_eq!(
            classify_setting_broadcast(WM_SYSCOLORCHANGE, 0, None),
            theme_only
        );
        assert_eq!(
            classify_setting_broadcast(WM_THEMECHANGED, 0, None),
            theme_only
        );

        // Locale-only broadcast.
        assert_eq!(
            classify_setting_broadcast(WM_SETTINGCHANGE, 0, Some("intl")),
            SettingRefreshMask {
                locale: true,
                ..SettingRefreshMask::NONE
            }
        );

        // Accessibility updates text scale and theme.
        assert_eq!(
            classify_setting_broadcast(WM_SETTINGCHANGE, 0, Some("Accessibility")),
            SettingRefreshMask {
                text_scale: true,
                theme: true,
                ..SettingRefreshMask::NONE
            }
        );

        // Shell geometry broadcasts.
        let shell_only = SettingRefreshMask {
            shell_geometry: true,
            ..SettingRefreshMask::NONE
        };
        assert_eq!(
            classify_setting_broadcast(WM_SETTINGCHANGE, SPI_SETWORKAREA.0 as usize, None),
            shell_only
        );
        assert_eq!(
            classify_setting_broadcast(WM_SETTINGCHANGE, 0, Some("TraySettings")),
            shell_only
        );
        assert_eq!(
            classify_setting_broadcast(WM_SETTINGCHANGE, 0, Some("Taskbar")),
            shell_only
        );

        // Safe fallbacks: null lparam + zero wparam, or unrecognized non-empty area -> ALL.
        assert_eq!(
            classify_setting_broadcast(WM_SETTINGCHANGE, 0, None),
            SettingRefreshMask::ALL
        );
        assert_eq!(
            classify_setting_broadcast(WM_SETTINGCHANGE, 0, Some("UndocumentedShellArea")),
            SettingRefreshMask::ALL
        );
    }

    #[test]
    fn setting_refresh_mask_coalesces_burst_and_clears_on_take() {
        let mut pending = SettingRefreshMask::NONE;
        assert!(pending.is_empty());

        // Burst of WM_SETTINGCHANGE("ImmersiveColorSet") + WM_THEMECHANGED + WM_SYSCOLORCHANGE + WM_SETTINGCHANGE("TraySettings")
        pending.merge(classify_setting_broadcast(
            WM_SETTINGCHANGE,
            0,
            Some("ImmersiveColorSet"),
        ));
        pending.merge(classify_setting_broadcast(WM_THEMECHANGED, 0, None));
        pending.merge(classify_setting_broadcast(WM_SYSCOLORCHANGE, 0, None));
        pending.merge(classify_setting_broadcast(
            WM_SETTINGCHANGE,
            0,
            Some("TraySettings"),
        ));
        // Unrelated "Environment" broadcast does not broaden the mask.
        pending.merge(classify_setting_broadcast(
            WM_SETTINGCHANGE,
            0,
            Some("Environment"),
        ));

        let taken = pending.take();
        assert_eq!(
            taken,
            SettingRefreshMask {
                shell_geometry: true,
                theme: true,
                text_scale: false,
                locale: false,
            }
        );
        assert!(pending.is_empty());
    }

    #[test]
    fn palette_partial_eq_detects_unchanged_and_changed_palettes() {
        let a = build_palette(true, (0x00, 0x78, 0xD4));
        let b = build_palette(true, (0x00, 0x78, 0xD4));
        let c = build_palette(false, (0x00, 0x78, 0xD4));
        let d = build_palette(true, (0xE8, 0x11, 0x23));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
    }

    #[test]
    fn pointer_press_state_enforces_wcag_2_5_2_pointer_cancellation() {
        let mut press: PointerPressState<SettingsHit> = PointerPressState::default();
        assert!(!press.is_armed());
        assert_eq!(press.active_hit(), None);

        // Stray release without prior mouse down never activates.
        assert_eq!(press.release(&SettingsHit::ResetSettings), None);
        assert!(!press.is_armed());

        // Same-target press and release activates on up-event.
        press.arm(SettingsHit::ConfirmResetSettings);
        assert!(press.is_armed());
        assert_eq!(press.active_hit(), Some(&SettingsHit::ConfirmResetSettings));
        assert!(!press.update_hover(&SettingsHit::ConfirmResetSettings));
        assert_eq!(
            press.release(&SettingsHit::ConfirmResetSettings),
            Some(SettingsHit::ConfirmResetSettings)
        );
        assert!(!press.is_armed());
        assert_eq!(press.active_hit(), None);

        // Dragging off clears pressed feedback and aborts activation on release.
        press.arm(SettingsHit::TimeRuleRemove(0));
        assert!(press.update_hover(&SettingsHit::None));
        assert_eq!(press.active_hit(), None);
        assert!(press.is_armed());
        assert_eq!(press.release(&SettingsHit::None), None);
        assert!(!press.is_armed());

        // Dragging off and back onto the same button restores pressed feedback and activates.
        press.arm(SettingsHit::HotkeyRemove(1));
        assert!(press.update_hover(&SettingsHit::CloseButton));
        assert_eq!(press.active_hit(), None);
        assert!(press.update_hover(&SettingsHit::HotkeyRemove(1)));
        assert_eq!(press.active_hit(), Some(&SettingsHit::HotkeyRemove(1)));
        assert_eq!(
            press.release(&SettingsHit::HotkeyRemove(1)),
            Some(SettingsHit::HotkeyRemove(1))
        );

        // Releasing over a different button aborts activation.
        press.arm(SettingsHit::CloseButton);
        assert_eq!(press.release(&SettingsHit::ResetSettings), None);
        assert!(!press.is_armed());

        // Capture loss / cancel clears armed state cleanly without activating.
        let mut panel_press: PointerPressState<PanelHit> = PointerPressState::default();
        panel_press.arm(PanelHit::FooterPowerButton);
        assert!(panel_press.cancel());
        assert!(!panel_press.is_armed());
        assert_eq!(panel_press.active_hit(), None);
        assert!(!panel_press.cancel());
        assert_eq!(panel_press.release(&PanelHit::FooterPowerButton), None);

        // Intro buttons follow the same rules.
        let mut intro_press: PointerPressState<IntroHit> = PointerPressState::default();
        assert_eq!(intro_press.release(&IntroHit::Dismiss), None);
        intro_press.arm(IntroHit::OpenPanel);
        assert!(intro_press.update_hover(&IntroHit::Dismiss));
        assert_eq!(intro_press.active_hit(), None);
        assert_eq!(intro_press.release(&IntroHit::Dismiss), None);
    }

    #[test]
    fn stepper_and_language_keyboard_helpers_handle_rtl_and_bounds() {
        // LTR: Up/Right increment, Down/Left decrement, Home/End map directly.
        assert_eq!(
            classify_stepper_key(VK_UP.0 as u32, false),
            Some(StepperKeyAction::Increment)
        );
        assert_eq!(
            classify_stepper_key(VK_DOWN.0 as u32, false),
            Some(StepperKeyAction::Decrement)
        );
        assert_eq!(
            classify_stepper_key(VK_RIGHT.0 as u32, false),
            Some(StepperKeyAction::Increment)
        );
        assert_eq!(
            classify_stepper_key(VK_LEFT.0 as u32, false),
            Some(StepperKeyAction::Decrement)
        );
        assert_eq!(
            classify_stepper_key(VK_HOME.0 as u32, false),
            Some(StepperKeyAction::Home)
        );
        assert_eq!(
            classify_stepper_key(VK_END.0 as u32, false),
            Some(StepperKeyAction::End)
        );

        // RTL: Up/Down keep semantic direction, Left/Right invert.
        assert_eq!(
            classify_stepper_key(VK_UP.0 as u32, true),
            Some(StepperKeyAction::Increment)
        );
        assert_eq!(
            classify_stepper_key(VK_DOWN.0 as u32, true),
            Some(StepperKeyAction::Decrement)
        );
        assert_eq!(
            classify_stepper_key(VK_RIGHT.0 as u32, true),
            Some(StepperKeyAction::Decrement)
        );
        assert_eq!(
            classify_stepper_key(VK_LEFT.0 as u32, true),
            Some(StepperKeyAction::Increment)
        );

        // Language option stepping clamps at 0 and total - 1 and supports Home/End.
        let total = tt_i18n::LANGUAGES.len() + 1;
        assert_eq!(step_language_option(0, total, VK_UP.0 as u32), Some(0));
        assert_eq!(step_language_option(0, total, VK_DOWN.0 as u32), Some(1));
        assert_eq!(
            step_language_option(1, total, VK_END.0 as u32),
            Some(total - 1)
        );
        assert_eq!(
            step_language_option(total - 1, total, VK_DOWN.0 as u32),
            Some(total - 1)
        );
        assert_eq!(step_language_option(3, total, VK_HOME.0 as u32), Some(0));

        // Active language index lookup.
        let mut settings = AppSettings {
            language: "system".into(),
            ..Default::default()
        };
        assert_eq!(active_language_option_index(&settings), 0);
        if let Some(first_lang) = tt_i18n::LANGUAGES.first() {
            settings.language = first_lang.code.to_string();
            assert_eq!(active_language_option_index(&settings), 1);
        }
        settings.language = "xx-INVALID".into();
        assert_eq!(active_language_option_index(&settings), 0);
    }

    #[test]
    fn settings_live_status_text_preserves_precedence_above_sensor_status() {
        let catalog = Catalog::load("en");
        let strings = PanelStrings::default();
        let sensor_err = SensorError::PermissionDenied;

        // Higher-priority warnings/report/update status stay strictly ahead of sensor status.
        assert_eq!(
            settings_live_status_text_for(
                Some("Save failed"),
                Some("Report copied"),
                &UpdateStatus::Checking,
                Some((Some(120.0), Some(&sensor_err))),
                &catalog,
                &strings,
            ),
            "Save failed"
        );
        assert_eq!(
            settings_live_status_text_for(
                None,
                Some("Report copied"),
                &UpdateStatus::Checking,
                Some((Some(120.0), Some(&sensor_err))),
                &catalog,
                &strings,
            ),
            "Report copied"
        );
        assert_eq!(
            settings_live_status_text_for(
                None,
                None,
                &UpdateStatus::Checking,
                Some((Some(120.0), Some(&sensor_err))),
                &catalog,
                &strings,
            ),
            catalog.t("TT_UPDATE_CHECKING")
        );

        // When higher-priority statuses are idle, Light Sensor error and reading surface.
        assert_eq!(
            settings_live_status_text_for(
                None,
                None,
                &UpdateStatus::Idle,
                Some((None, Some(&sensor_err))),
                &catalog,
                &strings,
            ),
            format_sensor_error(&sensor_err, &strings)
        );
        assert!(settings_live_status_text_for(
            None,
            None,
            &UpdateStatus::Idle,
            Some((Some(123.4), None)),
            &catalog,
            &strings,
        )
        .contains("123.4 lux"));
        assert_eq!(
            settings_live_status_text_for(
                None,
                None,
                &UpdateStatus::Idle,
                None,
                &catalog,
                &strings,
            ),
            ""
        );
    }

    #[test]
    fn sensor_a11y_throttle_deduplicates_jitter_and_announces_errors_immediately() {
        let mut throttle = SensorA11yThrottle::default();
        let t0 = Instant::now();

        // First live reading announces immediately.
        assert!(throttle.should_announce(Some(100.04), None, t0));
        // Sub-0.1 lux jitter formats identically ("100.0") and is suppressed.
        assert!(!throttle.should_announce(Some(100.01), None, t0 + Duration::from_secs(5),));
        // Distinct reading within cooldown is suppressed.
        assert!(!throttle.should_announce(Some(115.0), None, t0 + Duration::from_millis(500),));
        // Distinct reading once cooldown elapses announces.
        let t1 = t0 + SENSOR_A11Y_LUX_COOLDOWN;
        assert!(throttle.should_announce(Some(115.0), None, t1));

        // Error transition announces immediately even within cooldown.
        let t2 = t1 + Duration::from_millis(100);
        let read_err = SensorError::ReadFailed("COM error".into());
        assert!(throttle.should_announce(None, Some(&read_err), t2));
        // Identical error does not re-announce.
        assert!(!throttle.should_announce(None, Some(&read_err), t2 + Duration::from_secs(10),));
        // Recovery to a live reading announces immediately even within cooldown.
        assert!(throttle.should_announce(Some(115.0), None, t2 + Duration::from_millis(200),));
    }

    #[test]
    fn resolve_action_target_uses_hybrid_individual_lerp_and_preserves_skip_sentinel() {
        let mut monitors = MonitorInfo::mock_monitors();
        let m0 = monitors.remove(0);
        let m1 = monitors.remove(0);
        let m2 = MonitorInfo {
            id: "mon-skip".into(),
            key: "key-skip".into(),
            ..m0.clone()
        };

        let mut ev_monitors = std::collections::BTreeMap::new();
        ev_monitors.insert(m0.key.clone(), 40);
        ev_monitors.insert(m2.key.clone(), -1);
        let mut lerp_monitors = std::collections::BTreeMap::new();
        lerp_monitors.insert(m0.key.clone(), 55);

        let action = ScheduledAction {
            event: tt_automation::ResolvedEvent {
                event: tt_automation::AdjustmentEvent {
                    time: "08:00".into(),
                    brightness: 80,
                    monitors: ev_monitors,
                    use_sun_calc: false,
                    sun_calc: None,
                    offset: 0,
                },
                minutes: 8 * 60,
            },
            lerp: Some(LerpResult::Individual {
                linked: 70,
                monitors: lerp_monitors,
            }),
            speed: AdjustmentSpeed::Instant,
            instant: true,
        };

        // Overridden monitor receives interpolated individual brightness.
        assert_eq!(
            AppState::resolve_action_target_for_monitor(&action, &m0),
            Some(55)
        );
        // Non-overridden monitor receives interpolated linked brightness instead of uninterpolated rule brightness.
        assert_eq!(
            AppState::resolve_action_target_for_monitor(&action, &m1),
            Some(70)
        );
        // Negative skip sentinel is preserved as None.
        assert_eq!(
            AppState::resolve_action_target_for_monitor(&action, &m2),
            None
        );
    }

    #[test]
    fn light_sensor_error_backoff_doubles_and_caps_at_60s() {
        assert_eq!(effective_light_sensor_backoff_ms(1_000, 0), 1_000);
        assert_eq!(effective_light_sensor_backoff_ms(1_000, 1), 2_000);
        assert_eq!(effective_light_sensor_backoff_ms(1_000, 2), 4_000);
        assert_eq!(effective_light_sensor_backoff_ms(1_000, 3), 8_000);
        assert_eq!(effective_light_sensor_backoff_ms(1_000, 6), 60_000);
        assert_eq!(effective_light_sensor_backoff_ms(1_000, 16), 60_000);
        assert_eq!(effective_light_sensor_backoff_ms(1_000, 99), 60_000);
    }

    #[test]
    fn hdr_sdr_route_requires_active_hdr_and_falls_back_to_hardware() {
        let mut settings = AppSettings::default();
        let mut mon = MonitorInfo::mock_monitors()[0].clone();
        settings.sdr_as_main_slider.push(mon.key.clone());

        mon.is_hdr = false;
        assert!(matches!(
            resolve_brightness_route(&mon, &settings, 60),
            BrightnessRoute::Hardware { .. }
        ));

        mon.is_hdr = true;
        assert_eq!(
            resolve_brightness_route(&mon, &settings, 60),
            BrightnessRoute::Sdr(60)
        );
    }

    #[test]
    fn apply_brightness_echo_preserves_extended_minimum_and_separates_channels() {
        let mut settings = AppSettings::default();
        let mut monitors = vec![MonitorInfo::mock_monitors()[0].clone()];
        let mon_id = monitors[0].id.clone();
        let mon_key = monitors[0].key.clone();
        settings.extend_minimum_displays.push(mon_key.clone());
        settings.extend_minimum_breakpoints.insert(mon_key, 25);
        let (expected_hw, expected_gamma) = tt_core::split_extended_minimum(15, 25);
        assert_eq!(expected_hw, 0);
        assert_eq!(expected_gamma, 68);
        monitors[0].brightness = 15;
        monitors[0].gamma_brightness = Some(expected_gamma);

        let mut confirmed = HashMap::new();
        let mut targets = HashMap::new();
        let now = Instant::now();

        // Hardware echo 0 + Gamma echo matching split_extended_minimum(15, 25) keeps UI brightness at 15.
        assert!(apply_brightness_echo(
            &mon_id,
            expected_hw,
            expected_hw as u32,
            BrightnessChannel::Hardware,
            false,
            &settings,
            &mut monitors,
            &mut confirmed,
            &mut targets,
        ));
        assert_eq!(monitors[0].brightness, 15);

        assert!(apply_brightness_echo(
            &mon_id,
            expected_gamma,
            expected_gamma as u32,
            BrightnessChannel::Gamma,
            false,
            &settings,
            &mut monitors,
            &mut confirmed,
            &mut targets,
        ));
        assert_eq!(monitors[0].gamma_brightness, Some(expected_gamma));
        assert_eq!(monitors[0].brightness, 15);

        // Expanded SDR echo must update sdr_white_level_nits without overwriting m.brightness.
        assert!(apply_brightness_echo(
            &mon_id,
            82,
            408,
            BrightnessChannel::Sdr,
            false,
            &settings,
            &mut monitors,
            &mut confirmed,
            &mut targets,
        ));
        assert!(monitors[0].sdr_white_level_nits.is_some());
        assert_eq!(monitors[0].brightness, 15);

        // Pending Hardware target suppresses stale Hardware echo, but does NOT suppress Gamma echo.
        targets.insert((mon_id.clone(), BrightnessChannel::Hardware), (now, 80));
        assert!(!apply_brightness_echo(
            &mon_id,
            40,
            40,
            BrightnessChannel::Hardware,
            false,
            &settings,
            &mut monitors,
            &mut confirmed,
            &mut targets,
        ));
        assert!(apply_brightness_echo(
            &mon_id,
            72,
            72,
            BrightnessChannel::Gamma,
            false,
            &settings,
            &mut monitors,
            &mut confirmed,
            &mut targets,
        ));
        assert_eq!(monitors[0].gamma_brightness, Some(72));
    }

    #[test]
    fn merge_refreshed_monitors_preserves_gamma_and_queues_non_hdr_restore() {
        let mut settings = AppSettings::default();
        let (expected_hw, expected_gamma) = tt_core::split_extended_minimum(15, 25);
        assert_eq!(expected_hw, 0);
        assert_eq!(expected_gamma, 68);
        let mut prev = MonitorInfo::mock_monitors();
        prev[0].is_hdr = false;
        prev[0].gamma_brightness = Some(expected_gamma);
        prev[1].is_hdr = true;
        prev[1].gamma_brightness = Some(50);
        settings.extend_minimum_displays.push(prev[0].key.clone());
        settings
            .extend_minimum_breakpoints
            .insert(prev[0].key.clone(), 25);

        let mut refreshed = MonitorInfo::mock_monitors();
        refreshed[0].is_hdr = false;
        refreshed[0].brightness = expected_hw;
        refreshed[0].gamma_brightness = None;
        refreshed[1].is_hdr = true;
        refreshed[1].brightness = 70;
        refreshed[1].gamma_brightness = None;

        let restores = merge_refreshed_monitors(&prev, &mut refreshed, &settings);
        assert_eq!(refreshed[0].gamma_brightness, Some(expected_gamma));
        assert_eq!(refreshed[0].brightness, 15);
        assert_eq!(refreshed[1].gamma_brightness, Some(50));
        // Only the non-HDR display with gamma < 100 should be queued for gamma restore.
        assert_eq!(restores, vec![(refreshed[0].id.clone(), expected_gamma)]);
    }

    #[test]
    fn apply_external_os_brightness_updates_internal_without_touching_external() {
        let settings = AppSettings::default();
        let mut monitors = MonitorInfo::mock_monitors();
        monitors[0].is_internal = true;
        monitors[0].brightness = 40;
        monitors[1].is_internal = false;
        monitors[1].monitor_type = tt_core::MonitorType::DdcCi;
        monitors[1].brightness = 75;
        let mut confirmed = HashMap::new();
        let mut targets = HashMap::new();

        assert!(apply_external_os_brightness(
            62,
            &settings,
            &mut monitors,
            &mut confirmed,
            &mut targets,
        ));
        assert_eq!(monitors[0].brightness, 62);
        assert_eq!(monitors[1].brightness, 75);
        assert_eq!(
            confirmed.get(&monitors[0].id).map(|m| m.brightness),
            Some(62)
        );
    }

    #[test]
    fn collect_auto_apply_targets_respects_skip_disabled_quarantine_and_dedup() {
        let mut monitors = MonitorInfo::mock_monitors();
        // Ensure 3 monitors for testing skip, quarantine, and eligible.
        let mut m2 = monitors[1].clone();
        m2.id = "mon-2".to_string();
        m2.key = "KEY-2".to_string();
        monitors.push(m2);

        let mut settings = AppSettings::default();
        settings
            .skip_auto_apply_displays
            .push(monitors[0].key.clone());
        monitors[1].ddc_quarantined = true;

        let mut known = std::collections::BTreeMap::new();
        known.insert(tt_core::known_display_key(&monitors[0]).to_string(), 30);
        known.insert(tt_core::known_display_key(&monitors[1]).to_string(), 40);
        known.insert(tt_core::known_display_key(&monitors[2]).to_string(), 55);

        let mut window = AutoApplyWindow::new();

        let first =
            collect_auto_apply_targets(&monitors, &settings, &known, Some(&window.applied_keys));
        assert_eq!(first, vec![(2, "KEY-2".to_string(), 55)]);
        for (_, key, _) in &first {
            window.applied_keys.insert(key.clone());
        }

        // Second refresh in same wake window deduplicates already-applied monitor.
        let second =
            collect_auto_apply_targets(&monitors, &settings, &known, Some(&window.applied_keys));
        assert!(second.is_empty());
    }
}
