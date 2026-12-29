use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use tt_core::{
    apply_linked_delta, default_settings_path, load_settings_or_default, save_settings,
    AppSettings, BackdropMode, MonitorInfo, ThemeMode,
};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1HwndRenderTarget, ID2D1RenderTarget, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, ValidateRect, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, ReleaseCapture, SetCapture, TrackMouseEvent, UnregisterHotKey, MOD_ALT,
    MOD_CONTROL, MOD_NOREPEAT, TME_LEAVE, TRACKMOUSEEVENT, VK_DOWN, VK_ESCAPE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos,
    GetMessageW, GetWindowLongPtrW, IsWindowVisible, KillTimer, LoadCursorW, PostQuitMessage,
    RegisterClassExW, SetForegroundWindow, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, TranslateMessage, CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW,
    GWLP_USERDATA, HWND_TOPMOST, IDC_ARROW, LWA_ALPHA, MSG, SWP_NOACTIVATE, SWP_SHOWWINDOW,
    SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE, WA_INACTIVE, WM_ACTIVATE, WM_CLOSE, WM_COMMAND,
    WM_CREATE, WM_DESTROY, WM_DPICHANGED, WM_HOTKEY, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_SETTINGCHANGE, WM_SIZE, WM_TIMER, WNDCLASSEXW,
    WS_CAPTION, WS_CLIPCHILDREN, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_MINIMIZEBOX, WS_OVERLAPPED, WS_POPUP, WS_SYSMENU,
};

use crate::ipc::{IpcClient, IpcMessage, WorkerStatus, WM_APP_IPC};
use crate::memory::{current_process_memory, process_memory_by_pid, MemoryStats};
use crate::renderer::{
    draw_brightness_panel, draw_overlay, draw_settings_window, PanelHit, PanelLayout,
    PanelRenderState, RenderResources, SettingsHit, SettingsLayout, SettingsRenderState,
    OVERLAY_WIDTH_DIP, PANEL_WIDTH_DIP, SETTINGS_HEIGHT_DIP, SETTINGS_WIDTH_DIP,
};
use crate::theme::{
    apply_dwm_styling, build_palette, is_windows_11, read_windows_accent_color, resolve_is_dark,
    taskbar_uses_dark_theme, Palette,
};
use crate::tray::{
    TrayIcon, MENU_QUIT, MENU_REFRESH, MENU_SETTINGS, MENU_TOGGLE_PANEL, WM_APP_TRAY,
};

const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_LBUTTONUP_MSG: u32 = 0x0202;
const WM_RBUTTONUP_MSG: u32 = 0x0205;

const TIMER_OVERLAY_HIDE: usize = 1;
const TIMER_MEMORY_REFRESH: usize = 2;

const HOTKEY_UP_ID: i32 = 1;
const HOTKEY_DOWN_ID: i32 = 2;

const PANEL_CLASS: PCWSTR = w!("TwinkleTrayRs.Panel");
const OVERLAY_CLASS: PCWSTR = w!("TwinkleTrayRs.Overlay");
const SETTINGS_CLASS: PCWSTR = w!("TwinkleTrayRs.Settings");

pub struct LaunchOptions {
    pub show_on_start: bool,
    pub mock_mode: bool,
    pub theme_override: Option<ThemeMode>,
}

/// Deferred Win32 window operations executed **after** dropping any `RefMut<AppState>` borrow,
/// eliminating synchronous WndProc re-entrancy (`BorrowMutError` / `0xC0000409`).
#[derive(Debug, Clone)]
enum DeferredAction {
    ShowPanel { activate: bool },
    ResizePanelIfVisible,
    HidePanel,
    ShowOverlay,
    HideOverlay,
    ShowSettings,
    HideSettings,
    RefreshDwmOnVisible,
    RenderPanel,
    RenderSettings,
    ShowTrayMenu { panel_visible: bool },
}

struct AppState {
    res: Option<RenderResources>,
    settings: AppSettings,
    is_win11: bool,
    accent_rgb: (u8, u8, u8),
    palette: Palette,

    panel_hwnd: HWND,
    overlay_hwnd: HWND,
    settings_hwnd: HWND,

    panel_rt: Option<ID2D1HwndRenderTarget>,
    overlay_rt: Option<ID2D1HwndRenderTarget>,
    settings_rt: Option<ID2D1HwndRenderTarget>,

    tray: Option<TrayIcon>,
    ipc: Option<IpcClient>,
    worker_status: WorkerStatus,
    monitors: Vec<MonitorInfo>,
    expanded_contrast: HashSet<String>,

    panel_hover: PanelHit,
    panel_active_slider: Option<(usize, bool)>,
    panel_tracking_mouse: bool,
    last_ipc_send: Instant,

    settings_hover: SettingsHit,
    settings_tracking_mouse: bool,
    self_mem: MemoryStats,
    worker_mem: Option<MemoryStats>,
    last_toggle_time: Instant,
}

impl AppState {
    fn is_dark(&self) -> bool {
        resolve_is_dark(self.settings.theme)
    }

    fn effective_backdrop(&self) -> BackdropMode {
        if self.is_win11 && self.settings.backdrop != BackdropMode::Solid {
            self.settings.backdrop
        } else {
            BackdropMode::Solid
        }
    }

    fn ensure_res(&mut self) -> Option<&RenderResources> {
        if self.res.is_none() {
            self.res = RenderResources::new().ok();
        }
        self.res.as_ref()
    }

    fn release_graphics_if_idle(&mut self) {
        let any_visible = unsafe {
            IsWindowVisible(self.panel_hwnd).as_bool()
                || IsWindowVisible(self.overlay_hwnd).as_bool()
                || IsWindowVisible(self.settings_hwnd).as_bool()
        };
        if !any_visible {
            self.panel_rt = None;
            self.overlay_rt = None;
            self.settings_rt = None;
            self.res = None;
        }
    }

    fn refresh_palette(&mut self) -> Vec<DeferredAction> {
        self.accent_rgb = read_windows_accent_color();
        self.palette = build_palette(self.is_dark(), self.is_win11, self.accent_rgb);
        if let Some(tray) = self.tray.as_mut() {
            tray.update_theme(taskbar_uses_dark_theme());
        }
        vec![DeferredAction::RefreshDwmOnVisible]
    }

    fn panel_layout(&self) -> PanelLayout {
        PanelLayout::compute(
            PANEL_WIDTH_DIP,
            &self.monitors,
            &self.expanded_contrast,
            self.settings.show_percentage,
        )
    }

    fn save_settings(&self) {
        let _ = save_settings(&default_settings_path(), &self.settings);
    }

    fn render_panel(&mut self) {
        if !unsafe { IsWindowVisible(self.panel_hwnd).as_bool() } {
            return;
        }
        if self.res.is_none() {
            self.res = RenderResources::new().ok();
        }
        let Some(res) = self.res.as_ref() else {
            return;
        };
        let layout = self.panel_layout();
        let dpi = window_dpi(self.panel_hwnd);
        let backdrop_transparent = self.is_win11 && self.settings.backdrop != BackdropMode::Solid;

        let rt = match ensure_rt(&mut self.panel_rt, res, self.panel_hwnd, dpi) {
            Some(r) => r,
            None => return,
        };
        unsafe {
            rt.BeginDraw();
            let state = PanelRenderState {
                monitors: &self.monitors,
                settings: &self.settings,
                worker_status: self.worker_status,
                expanded_contrast: &self.expanded_contrast,
                hovered: self.panel_hover,
                active_slider: self.panel_active_slider,
                backdrop_transparent,
                rounded_clip: self.is_win11 && !backdrop_transparent,
            };
            if let Ok(base) = windows::core::Interface::cast::<ID2D1RenderTarget>(&rt) {
                draw_brightness_panel(&base, res, &self.palette, &state, &layout);
            }
            if rt.EndDraw(None, None).is_err() {
                self.panel_rt = None;
            }
        }
    }

    fn render_overlay(&mut self) {
        if self.monitors.is_empty() || !unsafe { IsWindowVisible(self.overlay_hwnd).as_bool() } {
            return;
        }
        if self.res.is_none() {
            self.res = RenderResources::new().ok();
        }
        let Some(res) = self.res.as_ref() else {
            return;
        };
        let dpi = window_dpi(self.overlay_hwnd);
        let width = OVERLAY_WIDTH_DIP;
        let height = 24.0 + (self.monitors.len() as f32 * 28.0);
        let rt = match ensure_rt(&mut self.overlay_rt, res, self.overlay_hwnd, dpi) {
            Some(r) => r,
            None => return,
        };
        unsafe {
            rt.BeginDraw();
            if let Ok(base) = windows::core::Interface::cast::<ID2D1RenderTarget>(&rt) {
                draw_overlay(&base, res, &self.palette, &self.monitors, width, height);
            }
            if rt.EndDraw(None, None).is_err() {
                self.overlay_rt = None;
            }
        }
    }

    fn render_settings(&mut self) {
        if !unsafe { IsWindowVisible(self.settings_hwnd).as_bool() } {
            return;
        }
        if self.res.is_none() {
            self.res = RenderResources::new().ok();
        }
        let Some(res) = self.res.as_ref() else {
            return;
        };
        let dpi = window_dpi(self.settings_hwnd);
        let backdrop_transparent = self.is_win11 && self.settings.backdrop != BackdropMode::Solid;
        let rt = match ensure_rt(&mut self.settings_rt, res, self.settings_hwnd, dpi) {
            Some(r) => r,
            None => return,
        };
        unsafe {
            rt.BeginDraw();
            let state = SettingsRenderState {
                settings: &self.settings,
                self_mem: self.self_mem,
                worker_mem: self.worker_mem,
                worker_status: self.worker_status,
                hovered: self.settings_hover,
                backdrop_transparent,
            };
            if let Ok(base) = windows::core::Interface::cast::<ID2D1RenderTarget>(&rt) {
                draw_settings_window(
                    &base,
                    res,
                    &self.palette,
                    &state,
                    SETTINGS_WIDTH_DIP,
                    SETTINGS_HEIGHT_DIP,
                );
            }
            if rt.EndDraw(None, None).is_err() {
                self.settings_rt = None;
            }
        }
    }

    fn compute_panel_rect(&self) -> (HWND, i32, i32, i32, i32) {
        let layout = self.panel_layout();
        let dpi = window_dpi(self.panel_hwnd);
        let scale = dpi / 96.0;
        let w = (layout.width * scale).round() as i32;
        let h = (layout.height * scale).round() as i32;

        let mut cursor = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut cursor);
            let hmon = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(hmon, &mut mi);
            let work = mi.rcWork;
            let mon = mi.rcMonitor;
            let gap = (12.0 * scale).round() as i32;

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
            (self.panel_hwnd, x, y, w, h)
        }
    }

    fn compute_overlay_rect(&self) -> Option<(HWND, i32, i32, i32, i32, u32)> {
        if self.monitors.is_empty() {
            return None;
        }
        let dpi = window_dpi(self.overlay_hwnd);
        let scale = dpi / 96.0;
        let w = (OVERLAY_WIDTH_DIP * scale).round() as i32;
        let h = ((24.0 + self.monitors.len() as f32 * 28.0) * scale).round() as i32;
        unsafe {
            let mut cursor = POINT::default();
            let _ = GetCursorPos(&mut cursor);
            let hmon = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(hmon, &mut mi);
            let work = mi.rcWork;
            let gap = (20.0 * scale).round() as i32;
            let x = work.left + ((work.right - work.left) - w) / 2;
            let y = work.bottom - h - gap;
            let timeout = self.settings.overlay_timeout_ms.max(800).min(u32::MAX as u64) as u32;
            Some((self.overlay_hwnd, x, y, w, h, timeout))
        }
    }

    fn update_memory_stats(&mut self) {
        self.self_mem = current_process_memory();
        self.worker_mem = self.ipc.as_ref().and_then(|c| {
            let pid = c.worker_pid();
            if pid > 0 {
                process_memory_by_pid(pid)
            } else {
                None
            }
        });
    }

    fn restart_ipc(&mut self) {
        if let Some(old) = self.ipc.take() {
            old.shutdown();
        }
        self.worker_status = if self.settings.use_mock_monitors {
            WorkerStatus::Mock
        } else {
            WorkerStatus::Connecting
        };
        let client = IpcClient::start(self.panel_hwnd, self.settings.use_mock_monitors);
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
        for msg in msgs {
            match msg {
                IpcMessage::StatusChanged(s) => {
                    self.worker_status = s;
                    need_panel_repaint = true;
                }
                IpcMessage::Monitors(list) => {
                    let count_changed = list.len() != self.monitors.len();
                    self.monitors = list;
                    need_panel_repaint = true;
                    if count_changed {
                        need_resize = true;
                    }
                }
                IpcMessage::BrightnessUpdated { id, value, raw } => {
                    let is_dragging = self
                        .panel_active_slider
                        .and_then(|(idx, is_c)| (!is_c).then_some(idx))
                        .and_then(|idx| self.monitors.get(idx))
                        .map(|dm| dm.id == id)
                        .unwrap_or(false);
                    if !is_dragging {
                        if let Some(m) = self.monitors.iter_mut().find(|m| m.id == id) {
                            m.brightness = value;
                            m.brightness_raw = raw;
                            need_panel_repaint = true;
                        }
                    }
                }
                IpcMessage::Error(_) => {}
            }
        }
        let mut actions = Vec::new();
        if need_resize {
            actions.push(DeferredAction::ResizePanelIfVisible);
        } else if need_panel_repaint {
            actions.push(DeferredAction::RenderPanel);
        }
        actions
    }

    fn apply_brightness_change(&mut self, index: usize, new_val: u8, force_send: bool) {
        let clamped = new_val.min(100);
        let Some(current) = self.monitors.get(index) else {
            return;
        };
        if current.disabled {
            return;
        }
        let delta = clamped as i32 - current.brightness as i32;
        if delta == 0 && !force_send {
            return;
        }

        let updates = if self.settings.linked_levels {
            apply_linked_delta(&self.monitors, delta, true)
        } else {
            vec![(current.id.clone(), clamped)]
        };

        for (id, val) in &updates {
            if let Some(m) = self.monitors.iter_mut().find(|m| &m.id == id) {
                m.brightness = *val;
            }
        }

        let should_send = force_send || self.last_ipc_send.elapsed() >= Duration::from_millis(28);
        if should_send {
            if let Some(ipc) = self.ipc.as_ref() {
                for (id, val) in updates {
                    ipc.set_brightness(id, val);
                }
            }
            self.last_ipc_send = Instant::now();
        }
        self.render_panel();
    }

    fn apply_contrast_change(&mut self, index: usize, new_val: u8, force_send: bool) {
        let clamped = new_val.min(100);
        let Some(m) = self.monitors.get_mut(index) else {
            return;
        };
        if m.disabled || m.contrast == clamped {
            if !force_send {
                return;
            }
        }
        m.contrast = clamped;
        let id = m.id.clone();

        let should_send = force_send || self.last_ipc_send.elapsed() >= Duration::from_millis(28);
        if should_send {
            if let Some(ipc) = self.ipc.as_ref() {
                ipc.set_contrast(id, clamped);
            }
            self.last_ipc_send = Instant::now();
        }
        self.render_panel();
    }

    fn handle_hotkey_delta(&mut self, sign: i32) -> Vec<DeferredAction> {
        let step = self.settings.hotkey_percent.clamp(1, 50) as i32 * sign;
        let updates = apply_linked_delta(&self.monitors, step, true);
        if updates.is_empty() {
            return Vec::new();
        }
        for (id, val) in &updates {
            if let Some(m) = self.monitors.iter_mut().find(|m| &m.id == id) {
                m.brightness = *val;
            }
        }
        if let Some(ipc) = self.ipc.as_ref() {
            for (id, val) in updates {
                ipc.set_brightness(id, val);
            }
        }
        vec![DeferredAction::ShowOverlay, DeferredAction::RenderPanel]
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
                        (hwnd, x, y, w, h, s.is_dark(), s.effective_backdrop(), s.is_win11)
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
                if let Ok(mut s) = state.try_borrow_mut() {
                    resize_rt(&mut s.panel_rt, hwnd);
                    s.render_panel();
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
                    s.panel_rt = None;
                    s.last_toggle_time = Instant::now();
                    s.release_graphics_if_idle();
                }
            }
            DeferredAction::ShowOverlay => {
                let params = state.try_borrow().ok().and_then(|s| s.compute_overlay_rect());
                let Some((hwnd, x, y, w, h, timeout)) = params else {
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
                if let Ok(mut s) = state.try_borrow_mut() {
                    resize_rt(&mut s.overlay_rt, hwnd);
                    s.render_overlay();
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
                    s.overlay_rt = None;
                    s.release_graphics_if_idle();
                }
            }
            DeferredAction::ShowSettings => {
                let Some((hwnd, is_dark, bd, is_win11)) =
                    state.try_borrow_mut().ok().map(|mut s| {
                        s.update_memory_stats();
                        let _ = s.ensure_res();
                        (s.settings_hwnd, s.is_dark(), s.effective_backdrop(), s.is_win11)
                    })
                else {
                    continue;
                };
                unsafe {
                    apply_dwm_styling(hwnd, is_dark, bd, is_win11);
                    let _ = ShowWindow(hwnd, SW_SHOW);
                    let _ = SetForegroundWindow(hwnd);
                    let _ = SetTimer(hwnd, TIMER_MEMORY_REFRESH, 1000, None);
                }
                if let Ok(mut s) = state.try_borrow_mut() {
                    s.render_settings();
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
                    s.settings_rt = None;
                    s.release_graphics_if_idle();
                }
            }
            DeferredAction::RefreshDwmOnVisible => {
                let params = state.try_borrow().ok().map(|s| {
                    (
                        s.panel_hwnd,
                        s.settings_hwnd,
                        s.is_dark(),
                        s.effective_backdrop(),
                        s.is_win11,
                    )
                });
                if let Some((panel_hwnd, settings_hwnd, is_dark, bd, is_win11)) = params {
                    unsafe {
                        if IsWindowVisible(panel_hwnd).as_bool() {
                            apply_dwm_styling(panel_hwnd, is_dark, bd, is_win11);
                        }
                        if IsWindowVisible(settings_hwnd).as_bool() {
                            apply_dwm_styling(settings_hwnd, is_dark, bd, is_win11);
                        }
                    }
                }
            }
            DeferredAction::RenderPanel => {
                if let Ok(mut s) = state.try_borrow_mut() {
                    s.render_panel();
                }
            }
            DeferredAction::RenderSettings => {
                if let Ok(mut s) = state.try_borrow_mut() {
                    s.render_settings();
                }
            }
            DeferredAction::ShowTrayMenu { panel_visible } => {
                // TrackPopupMenuEx enters a modal message loop, so never hold RefCell borrow across it.
                if let Ok(s) = state.try_borrow() {
                    if let Some(tray) = s.tray.as_ref() {
                        tray.show_context_menu(panel_visible);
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
            if let Some(ipc) = s.ipc.as_ref() {
                ipc.refresh();
            }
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

        let mut settings = load_settings_or_default();
        if opts.mock_mode {
            settings.use_mock_monitors = true;
        }
        if let Some(t) = opts.theme_override {
            settings.theme = t;
        }

        let is_win11 = is_windows_11();
        let accent_rgb = read_windows_accent_color();
        let palette = build_palette(resolve_is_dark(settings.theme), is_win11, accent_rgb);

        let state = Rc::new(RefCell::new(AppState {
            res: None,
            settings,
            is_win11,
            accent_rgb,
            palette,
            panel_hwnd: HWND::default(),
            overlay_hwnd: HWND::default(),
            settings_hwnd: HWND::default(),
            panel_rt: None,
            overlay_rt: None,
            settings_rt: None,
            tray: None,
            ipc: None,
            worker_status: if opts.mock_mode {
                WorkerStatus::Mock
            } else {
                WorkerStatus::Connecting
            },
            monitors: if opts.mock_mode {
                MonitorInfo::mock_monitors()
            } else {
                Vec::new()
            },
            expanded_contrast: HashSet::new(),
            panel_hover: PanelHit::None,
            panel_active_slider: None,
            panel_tracking_mouse: false,
            last_ipc_send: Instant::now(),
            settings_hover: SettingsHit::None,
            settings_tracking_mouse: false,
            self_mem: current_process_memory(),
            worker_mem: None,
            last_toggle_time: Instant::now() - Duration::from_secs(1),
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

        let settings_style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let dpi = window_dpi(panel_hwnd);
        let scale = dpi / 96.0;
        let mut wr = RECT {
            left: 0,
            top: 0,
            right: (SETTINGS_WIDTH_DIP * scale).round() as i32,
            bottom: (SETTINGS_HEIGHT_DIP * scale).round() as i32,
        };
        let _ = AdjustWindowRectExForDpi(&mut wr, settings_style, false, Default::default(), dpi as u32);
        let state_ptr_settings = Rc::into_raw(state.clone());
        let settings_hwnd = CreateWindowExW(
            Default::default(),
            SETTINGS_CLASS,
            w!("Twinkle Tray Settings"),
            settings_style,
            160,
            140,
            wr.right - wr.left,
            wr.bottom - wr.top,
            None,
            None,
            hinstance,
            Some(state_ptr_settings.cast()),
        )?;

        {
            let mut s = state.borrow_mut();
            s.panel_hwnd = panel_hwnd;
            s.overlay_hwnd = overlay_hwnd;
            s.settings_hwnd = settings_hwnd;
            s.tray = Some(TrayIcon::new(panel_hwnd, taskbar_uses_dark_theme()));
            s.ipc = Some(IpcClient::start(panel_hwnd, s.settings.use_mock_monitors));
        }

        let _ = RegisterHotKey(
            panel_hwnd,
            HOTKEY_UP_ID,
            MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
            VK_UP.0 as u32,
        );
        let _ = RegisterHotKey(
            panel_hwnd,
            HOTKEY_DOWN_ID,
            MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
            VK_DOWN.0 as u32,
        );

        if opts.show_on_start {
            execute_actions(&state, vec![DeferredAction::ShowPanel { activate: true }]);
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = UnregisterHotKey(panel_hwnd, HOTKEY_UP_ID);
        let _ = UnregisterHotKey(panel_hwnd, HOTKEY_DOWN_ID);
        if let Ok(mut s) = state.try_borrow_mut() {
            if let Some(ipc) = s.ipc.take() {
                ipc.shutdown();
            }
            s.tray = None;
        }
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
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinstance,
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        lpszClassName: name,
        ..Default::default()
    };
    if RegisterClassExW(&wc) == 0 {
        return Err(windows::core::Error::from_win32());
    }
    Ok(())
}

unsafe extern "system" fn panel_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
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
            if let Ok(mut s) = state.try_borrow_mut() {
                s.render_panel();
                validate_window(hwnd);
            } else {
                validate_window(hwnd);
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            if let Ok(mut s) = state.try_borrow_mut() {
                resize_rt(&mut s.panel_rt, hwnd);
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            if let Ok(mut s) = state.try_borrow_mut() {
                s.panel_rt = None;
            }
            execute_actions(state, vec![DeferredAction::ResizePanelIfVisible]);
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == WA_INACTIVE as usize {
                execute_actions(state, vec![DeferredAction::HidePanel]);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 == VK_ESCAPE.0 as usize {
                execute_actions(state, vec![DeferredAction::HidePanel]);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            let (x, y) = mouse_dip(hwnd, lparam);
            if let Ok(mut s) = state.try_borrow_mut() {
                if !s.panel_tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    s.panel_tracking_mouse = true;
                }
                if let Some((idx, is_contrast)) = s.panel_active_slider {
                    let layout = s.panel_layout();
                    if let Some(row) = layout.rows.get(idx) {
                        if is_contrast {
                            if let Some(cs) = row.contrast_slider {
                                let val = cs.value_from_x(x);
                                s.apply_contrast_change(idx, val, false);
                            }
                        } else {
                            let val = row.brightness_slider.value_from_x(x);
                            s.apply_brightness_change(idx, val, false);
                        }
                    }
                } else {
                    let layout = s.panel_layout();
                    let hit = layout.hit_test(x, y);
                    if hit != s.panel_hover {
                        s.panel_hover = hit;
                        s.render_panel();
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Ok(mut s) = state.try_borrow_mut() {
                s.panel_tracking_mouse = false;
                if s.panel_active_slider.is_none() && s.panel_hover != PanelHit::None {
                    s.panel_hover = PanelHit::None;
                    s.render_panel();
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = mouse_dip(hwnd, lparam);
            let actions = if let Ok(mut s) = state.try_borrow_mut() {
                let layout = s.panel_layout();
                let hit = layout.hit_test(x, y);
                let mut acts = Vec::new();
                match hit {
                    PanelHit::BrightnessSlider(idx) => {
                        s.panel_active_slider = Some((idx, false));
                        let _ = SetCapture(hwnd);
                        if let Some(row) = layout.rows.get(idx) {
                            let val = row.brightness_slider.value_from_x(x);
                            s.apply_brightness_change(idx, val, true);
                        }
                    }
                    PanelHit::ContrastSlider(idx) => {
                        s.panel_active_slider = Some((idx, true));
                        let _ = SetCapture(hwnd);
                        if let Some(row) = layout.rows.get(idx) {
                            if let Some(cs) = row.contrast_slider {
                                let val = cs.value_from_x(x);
                                s.apply_contrast_change(idx, val, true);
                            }
                        }
                    }
                    PanelHit::ContrastToggle(idx) => {
                        if let Some(id) = s.monitors.get(idx).map(|m| m.id.clone()) {
                            if !s.expanded_contrast.remove(&id) {
                                s.expanded_contrast.insert(id);
                            }
                            acts.push(DeferredAction::ResizePanelIfVisible);
                        }
                    }
                    PanelHit::LinkButton => {
                        s.settings.linked_levels = !s.settings.linked_levels;
                        s.save_settings();
                        acts.push(DeferredAction::RenderPanel);
                    }
                    PanelHit::RefreshButton | PanelHit::RetryButton => {
                        if let Some(ipc) = s.ipc.as_ref() {
                            ipc.refresh();
                        }
                    }
                    PanelHit::SettingsButton => {
                        acts.push(DeferredAction::HidePanel);
                        acts.push(DeferredAction::ShowSettings);
                    }
                    PanelHit::None => {}
                }
                acts
            } else {
                Vec::new()
            };
            execute_actions(state, actions);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if let Ok(mut s) = state.try_borrow_mut() {
                if let Some((idx, is_contrast)) = s.panel_active_slider.take() {
                    let _ = ReleaseCapture();
                    if is_contrast {
                        if let Some(v) = s.monitors.get(idx).map(|m| m.contrast) {
                            s.apply_contrast_change(idx, v, true);
                        }
                    } else if let Some(v) = s.monitors.get(idx).map(|m| m.brightness) {
                        s.apply_brightness_change(idx, v, true);
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            if let Ok(mut s) = state.try_borrow_mut() {
                let step = if delta > 0 { 1 } else { -1 } * s.settings.scroll_amount.max(1) as i32;
                match s.panel_hover {
                    PanelHit::BrightnessSlider(idx) => {
                        if let Some(cur) = s.monitors.get(idx).map(|m| m.brightness as i32) {
                            let next = (cur + step).clamp(0, 100) as u8;
                            s.apply_brightness_change(idx, next, true);
                        }
                    }
                    PanelHit::ContrastSlider(idx) => {
                        if let Some(cur) = s.monitors.get(idx).map(|m| m.contrast as i32) {
                            let next = (cur + step).clamp(0, 100) as u8;
                            s.apply_contrast_change(idx, next, true);
                        }
                    }
                    _ => {}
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
                        if let Some(ipc) = s.ipc.as_ref() {
                            ipc.refresh();
                        }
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
        WM_HOTKEY => {
            let id = wparam.0 as i32;
            let sign = if id == HOTKEY_UP_ID {
                1
            } else if id == HOTKEY_DOWN_ID {
                -1
            } else {
                0
            };
            if sign != 0 {
                let acts = state
                    .try_borrow_mut()
                    .ok()
                    .map(|mut s| s.handle_hotkey_delta(sign))
                    .unwrap_or_default();
                execute_actions(state, acts);
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            let mut acts = state
                .try_borrow_mut()
                .ok()
                .map(|mut s| s.refresh_palette())
                .unwrap_or_default();
            acts.push(DeferredAction::RenderPanel);
            acts.push(DeferredAction::RenderSettings);
            execute_actions(state, acts);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = Rc::from_raw(ptr);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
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
            if let Ok(mut s) = state.try_borrow_mut() {
                s.render_overlay();
                validate_window(hwnd);
            } else {
                validate_window(hwnd);
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_OVERLAY_HIDE {
                execute_actions(state, vec![DeferredAction::HideOverlay]);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            if let Ok(mut s) = state.try_borrow_mut() {
                resize_rt(&mut s.overlay_rt, hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = Rc::from_raw(ptr);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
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
            if let Ok(mut s) = state.try_borrow_mut() {
                s.render_settings();
                validate_window(hwnd);
            } else {
                validate_window(hwnd);
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            if let Ok(mut s) = state.try_borrow_mut() {
                resize_rt(&mut s.settings_rt, hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            execute_actions(state, vec![DeferredAction::HideSettings]);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_MEMORY_REFRESH {
                if let Ok(mut s) = state.try_borrow_mut() {
                    s.update_memory_stats();
                    s.render_settings();
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = mouse_dip(hwnd, lparam);
            if let Ok(mut s) = state.try_borrow_mut() {
                if !s.settings_tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    s.settings_tracking_mouse = true;
                }
                let hit =
                    SettingsLayout::compute(SETTINGS_WIDTH_DIP, SETTINGS_HEIGHT_DIP).hit_test(x, y);
                if hit != s.settings_hover {
                    s.settings_hover = hit;
                    s.render_settings();
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Ok(mut s) = state.try_borrow_mut() {
                s.settings_tracking_mouse = false;
                if s.settings_hover != SettingsHit::None {
                    s.settings_hover = SettingsHit::None;
                    s.render_settings();
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = mouse_dip(hwnd, lparam);
            let acts = if let Ok(mut s) = state.try_borrow_mut() {
                let hit =
                    SettingsLayout::compute(SETTINGS_WIDTH_DIP, SETTINGS_HEIGHT_DIP).hit_test(x, y);
                let mut acts = Vec::new();
                let mut changed = false;
                match hit {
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
                    SettingsHit::ToggleLinked => {
                        s.settings.linked_levels = !s.settings.linked_levels;
                        changed = true;
                    }
                    SettingsHit::TogglePercentage => {
                        s.settings.show_percentage = !s.settings.show_percentage;
                        changed = true;
                    }
                    SettingsHit::ToggleMock => {
                        s.settings.use_mock_monitors = !s.settings.use_mock_monitors;
                        s.restart_ipc();
                        s.update_memory_stats();
                        changed = true;
                    }
                    SettingsHit::CloseButton => {
                        acts.push(DeferredAction::HideSettings);
                    }
                    SettingsHit::None => {}
                }
                if changed {
                    s.save_settings();
                    acts.push(DeferredAction::RenderSettings);
                    acts.push(DeferredAction::RenderPanel);
                }
                acts
            } else {
                Vec::new()
            };
            execute_actions(state, acts);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = Rc::from_raw(ptr);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn ensure_rt(
    slot: &mut Option<ID2D1HwndRenderTarget>,
    res: &RenderResources,
    hwnd: HWND,
    dpi: f32,
) -> Option<ID2D1HwndRenderTarget> {
    if let Some(rt) = slot.as_ref() {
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
        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi,
            dpiY: dpi,
            ..Default::default()
        };
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U { width: w, height: h },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        match res.d2d_factory.CreateHwndRenderTarget(&rt_props, &hwnd_props) {
            Ok(rt) => {
                *slot = Some(rt.clone());
                Some(rt)
            }
            Err(_) => None,
        }
    }
}

fn resize_rt(slot: &mut Option<ID2D1HwndRenderTarget>, hwnd: HWND) {
    if let Some(rt) = slot.as_ref() {
        unsafe {
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let w = (rc.right - rc.left).max(1) as u32;
            let h = (rc.bottom - rc.top).max(1) as u32;
            let _ = rt.Resize(&D2D_SIZE_U { width: w, height: h });
        }
    }
}

fn validate_window(hwnd: HWND) {
    unsafe {
        let _ = ValidateRect(hwnd, None);
    }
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
