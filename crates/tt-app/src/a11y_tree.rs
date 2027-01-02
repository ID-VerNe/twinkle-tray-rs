use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use accesskit::{
    Action, ActionHandler, ActionRequest, ActivationHandler, Live, Node, NodeId, Rect, Role,
    Toggled, Tree, TreeUpdate,
};
use tt_automation::light_sensor::SensorError;
use tt_core::{
    resolve_remap, AppSettings, AutomationPriority, BackdropMode, MonitorInfo, OverlayStyle,
    ScheduleTransitionSpeed, TaskbarScrollMode, ThemeMode, TrayMiddleClickAction,
};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::ipc::WorkerStatus;
use crate::renderer::{
    format_input_source_short, format_sensor_error, format_sensor_polling_summary,
    format_sensor_reading_line, hotkey_action_label, is_monitor_locked, normalize_bcp47_locale,
    panel_footer_title, EmptyDisplayReason, HotkeyRegStatus, IntroHit, IntroLayout, PanelBanner,
    PanelHit, PanelLayout, PanelStrings, SettingsHit, SettingsLayout, SettingsTab,
    ACTIVE_MONITOR_TARGET,
};

pub const PANEL_ROOT_ID: NodeId = NodeId(0x1000_0001);
pub const PANEL_STATUS_ID: NodeId = NodeId(0x1000_0002);
pub const PANEL_EMPTY_MSG_ID: NodeId = NodeId(0x1000_0003);
pub const PANEL_BANNER_ALERT_ID: NodeId = NodeId(0x1000_0004);
pub const SETTINGS_ROOT_ID: NodeId = NodeId(0x2000_0001);
pub const SETTINGS_TABLIST_ID: NodeId = NodeId(0x2000_0002);
pub const SETTINGS_STATUS_ID: NodeId = NodeId(0x2000_0003);
pub const SETTINGS_LANGUAGE_LISTBOX_ID: NodeId = NodeId(0x2000_0004);
pub const SETTINGS_RESET_ALERT_ID: NodeId = NodeId(0x2000_0005);
pub const SETTINGS_HOTKEY_CAPTURE_ALERT_ID: NodeId = NodeId(0x2000_0006);
pub const SETTINGS_MONITORS_EMPTY_GROUP_ID: NodeId = NodeId(0x2000_0007);
pub const SETTINGS_MONITORS_EMPTY_LABEL_ID: NodeId = NodeId(0x2000_0008);
pub const SETTINGS_SENSOR_STATUS_ID: NodeId = NodeId(0x2000_0009);
pub const SETTINGS_SENSOR_ALERT_ID: NodeId = NodeId(0x2000_000A);
pub const OVERLAY_ROOT_ID: NodeId = NodeId(0x3000_0001);
pub const OVERLAY_STATUS_ID: NodeId = NodeId(0x3000_0002);
pub const INTRO_ROOT_ID: NodeId = NodeId(0x4000_0001);
pub const INTRO_DESC_ID: NodeId = NodeId(0x4000_0002);

pub const HOTKEY_CYCLE_PROFILES: &[&[u8]] = &[
    &[25, 50, 75, 100],
    &[10, 50, 100],
    &[0, 50, 100],
    &[20, 40, 60, 80, 100],
    &[15, 35, 70, 100],
];

/// Normalizes a bundled `tt-i18n` locale code (e.g. `"zh_Hans"`) to a BCP 47 tag (`"zh-Hans"`).
pub fn bcp47_language_tag(code: &str) -> String {
    normalize_bcp47_locale(code)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum A11yWindowKind {
    Panel,
    Settings,
    Overlay,
    Intro,
}

impl A11yWindowKind {
    pub const fn to_wparam(self) -> WPARAM {
        match self {
            Self::Panel => WPARAM(0),
            Self::Overlay => WPARAM(1),
            Self::Settings => WPARAM(2),
            Self::Intro => WPARAM(3),
        }
    }

    pub const fn from_wparam(wparam: WPARAM) -> Option<Self> {
        match wparam.0 {
            0 => Some(Self::Panel),
            1 => Some(Self::Overlay),
            2 => Some(Self::Settings),
            3 => Some(Self::Intro),
            _ => None,
        }
    }
}

/// `LPARAM` marker passed by `DeferredActivationHandler::request_initial_tree` when posting
/// `WM_APP_A11Y_REFRESH` so initial UIA client attachment always populates the full tree even when
/// `A11yDirtyFlags` is clean. Normal scheduled refreshes pass `LPARAM(0)`.
pub const A11Y_REFRESH_ACTIVATION: isize = 1;

/// Decides whether a `WM_APP_A11Y_REFRESH` message should rebuild the UIA tree for `kind`.
///
/// Consumes `dirty.take_dirty(kind)` so any pending dirty bit is cleared, and returns `true` only
/// when `kind` was dirty OR `lparam` carries the explicit [`A11Y_REFRESH_ACTIVATION`] marker.
pub fn should_run_a11y_refresh(
    dirty: &mut A11yDirtyFlags,
    kind: A11yWindowKind,
    lparam: isize,
) -> bool {
    let was_dirty = dirty.take_dirty(kind);
    was_dirty || lparam == A11Y_REFRESH_ACTIVATION
}

/// Per-window dirty flags used to coalesce high-frequency AccessKit tree updates
/// into a single `WM_APP_A11Y_REFRESH` message per window per message-loop turn.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct A11yDirtyFlags {
    panel: bool,
    settings: bool,
    overlay: bool,
    intro: bool,
}

impl A11yDirtyFlags {
    /// Marks `kind` dirty and returns `true` iff it transitioned from clean to dirty.
    pub fn mark_dirty(&mut self, kind: A11yWindowKind) -> bool {
        let slot = self.slot_mut(kind);
        if *slot {
            false
        } else {
            *slot = true;
            true
        }
    }

    /// Clears `kind`'s dirty flag and returns its previous state.
    pub fn take_dirty(&mut self, kind: A11yWindowKind) -> bool {
        let slot = self.slot_mut(kind);
        let prev = *slot;
        *slot = false;
        prev
    }

    #[cfg(test)]
    pub const fn is_dirty(&self, kind: A11yWindowKind) -> bool {
        match kind {
            A11yWindowKind::Panel => self.panel,
            A11yWindowKind::Settings => self.settings,
            A11yWindowKind::Overlay => self.overlay,
            A11yWindowKind::Intro => self.intro,
        }
    }

    fn slot_mut(&mut self, kind: A11yWindowKind) -> &mut bool {
        match kind {
            A11yWindowKind::Panel => &mut self.panel,
            A11yWindowKind::Settings => &mut self.settings,
            A11yWindowKind::Overlay => &mut self.overlay,
            A11yWindowKind::Intro => &mut self.intro,
        }
    }
}

#[derive(Debug, Clone)]
pub struct A11yActionEvent {
    pub window: A11yWindowKind,
    pub request: ActionRequest,
}

/// Thread-safe queue used by `accesskit::ActionHandler` callbacks so COM/UIA calls never
/// re-entrantly borrow `RefCell<AppState>`.
#[derive(Clone)]
pub struct A11yActionQueue {
    events: Arc<Mutex<VecDeque<A11yActionEvent>>>,
    target_hwnd_raw: isize,
    action_msg: u32,
}

impl A11yActionQueue {
    pub fn new(target_hwnd_raw: isize, action_msg: u32) -> Self {
        Self {
            events: Arc::new(Mutex::new(VecDeque::new())),
            target_hwnd_raw,
            action_msg,
        }
    }

    pub fn handler(&self, window: A11yWindowKind) -> QueuedActionHandler {
        QueuedActionHandler {
            window,
            events: Arc::clone(&self.events),
            target_hwnd_raw: self.target_hwnd_raw,
            action_msg: self.action_msg,
        }
    }

    pub fn drain(&self) -> Vec<A11yActionEvent> {
        let mut out = Vec::new();
        if let Ok(mut guard) = self.events.lock() {
            while let Some(ev) = guard.pop_front() {
                out.push(ev);
            }
        }
        out
    }
}

pub struct QueuedActionHandler {
    window: A11yWindowKind,
    events: Arc<Mutex<VecDeque<A11yActionEvent>>>,
    target_hwnd_raw: isize,
    action_msg: u32,
}

impl ActionHandler for QueuedActionHandler {
    fn do_action(&mut self, request: ActionRequest) {
        if let Ok(mut guard) = self.events.lock() {
            guard.push_back(A11yActionEvent {
                window: self.window,
                request,
            });
        }
        if self.target_hwnd_raw != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(self.target_hwnd_raw as *mut _),
                    self.action_msg,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
}

/// Re-entrancy-safe `ActivationHandler` returning an initial root tree immediately and posting
/// a deferred refresh message so the full tree is built outside `WM_GETOBJECT`.
pub struct DeferredActivationHandler {
    root_id: NodeId,
    title: String,
    language: String,
    notify_hwnd_raw: isize,
    refresh_msg: u32,
    window_kind: A11yWindowKind,
}

impl DeferredActivationHandler {
    pub fn new(
        root_id: NodeId,
        title: impl Into<String>,
        language: impl AsRef<str>,
        notify_hwnd_raw: isize,
        refresh_msg: u32,
        window_kind: A11yWindowKind,
    ) -> Self {
        Self {
            root_id,
            title: title.into(),
            language: bcp47_language_tag(language.as_ref()),
            notify_hwnd_raw,
            refresh_msg,
            window_kind,
        }
    }

    #[cfg(test)]
    pub const fn window_kind(&self) -> A11yWindowKind {
        self.window_kind
    }

    pub const fn activation_lparam() -> LPARAM {
        LPARAM(A11Y_REFRESH_ACTIVATION)
    }
}

impl ActivationHandler for DeferredActivationHandler {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        if self.notify_hwnd_raw != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(self.notify_hwnd_raw as *mut _),
                    self.refresh_msg,
                    self.window_kind.to_wparam(),
                    Self::activation_lparam(),
                );
            }
        }
        let mut root = Node::new(Role::Window);
        root.set_label(self.title.clone());
        root.set_language(self.language.clone());
        Some(TreeUpdate {
            nodes: vec![(self.root_id, root)],
            tree: Some(Tree::new(self.root_id)),
            focus: self.root_id,
        })
    }
}

/// Structured runtime context snapshot for building the Panel UIA tree.
#[derive(Debug, Clone, Copy)]
pub struct PanelA11yContext<'a> {
    pub banner: Option<&'a PanelBanner>,
    pub language_tag: &'a str,
}

impl Default for PanelA11yContext<'_> {
    fn default() -> Self {
        Self {
            banner: None,
            language_tag: "en",
        }
    }
}

/// Structured runtime context snapshot for building the Settings UIA tree.
#[derive(Debug, Clone, Copy)]
pub struct SettingsA11yContext<'a> {
    pub live_status_text: &'a str,
    pub update_button_label: &'a str,
    pub update_action_enabled: bool,
    pub capturing_hotkey: Option<usize>,
    pub hotkey_statuses: &'a [HotkeyRegStatus],
    pub reset_confirm_pending: bool,
    pub language_dropdown_open: bool,
    pub expanded_time_rules: Option<&'a HashSet<usize>>,
    pub current_lux: Option<f64>,
    pub current_sensor_error: Option<&'a SensorError>,
    pub language_tag: &'a str,
}

impl Default for SettingsA11yContext<'_> {
    fn default() -> Self {
        Self {
            live_status_text: "",
            update_button_label: "",
            update_action_enabled: true,
            capturing_hotkey: None,
            hotkey_statuses: &[],
            reset_confirm_pending: false,
            language_dropdown_open: false,
            expanded_time_rules: None,
            current_lux: None,
            current_sensor_error: None,
            language_tag: "en",
        }
    }
}

/// Structured runtime context snapshot for building the Overlay UIA tree.
#[derive(Debug, Clone, Copy)]
pub struct OverlayA11yContext<'a> {
    pub strings: &'a PanelStrings,
    pub language_tag: &'a str,
}

fn fnv1a_64(tag: u64, parts: &[&[u8]]) -> NodeId {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325 ^ tag.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for part in parts {
        for &b in *part {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    // Keep high bit clear of fixed root constants and never return 0.
    NodeId((hash | 0x8000_0000_0000_0000).max(1))
}

pub fn panel_monitor_group_id(monitor_id: &str) -> NodeId {
    fnv1a_64(0x01, &[monitor_id.as_bytes()])
}

pub fn settings_hotkey_conflict_alert_id(index: usize) -> NodeId {
    fnv1a_64(0x21, &[&index.to_le_bytes()])
}

pub fn panel_hit_node_id(hit: &PanelHit) -> NodeId {
    match hit {
        PanelHit::None => PANEL_ROOT_ID,
        PanelHit::BannerRetry => fnv1a_64(0x10, &[b"banner_retry"]),
        PanelHit::BannerReenableDdc => fnv1a_64(0x10, &[b"banner_reenable"]),
        PanelHit::BannerDismiss => fnv1a_64(0x10, &[b"banner_dismiss"]),
        PanelHit::BrightnessSlider(id) => fnv1a_64(0x11, &[id.as_bytes()]),
        PanelHit::ContrastSlider(id) => fnv1a_64(0x12, &[id.as_bytes()]),
        PanelHit::VolumeSlider(id) => fnv1a_64(0x13, &[id.as_bytes()]),
        PanelHit::SdrSlider(id) => fnv1a_64(0x14, &[id.as_bytes()]),
        PanelHit::MuteToggle(id) => fnv1a_64(0x15, &[id.as_bytes()]),
        PanelHit::InputButton(id, code) => fnv1a_64(0x16, &[id.as_bytes(), &code.to_le_bytes()]),
        PanelHit::PowerButton(id) => fnv1a_64(0x17, &[id.as_bytes()]),
        PanelHit::FeaturesToggle(id) => fnv1a_64(0x18, &[id.as_bytes()]),
        PanelHit::FooterPowerButton => fnv1a_64(0x19, &[b"footer_power"]),
        PanelHit::LinkButton => fnv1a_64(0x19, &[b"footer_link"]),
        PanelHit::RefreshButton => fnv1a_64(0x19, &[b"footer_refresh"]),
        PanelHit::SettingsButton => fnv1a_64(0x19, &[b"footer_settings"]),
        PanelHit::RetryButton => fnv1a_64(0x19, &[b"empty_retry"]),
        PanelHit::TroubleshootingLink => fnv1a_64(0x19, &[b"empty_troubleshoot"]),
        PanelHit::EmptyOpenSettings => fnv1a_64(0x19, &[b"empty_open_settings"]),
    }
}

pub fn intro_hit_node_id(hit: IntroHit) -> NodeId {
    match hit {
        IntroHit::None => INTRO_ROOT_ID,
        IntroHit::OpenPanel => fnv1a_64(0x30, &[b"intro_open_panel"]),
        IntroHit::Dismiss => fnv1a_64(0x30, &[b"intro_dismiss"]),
    }
}

pub fn settings_hit_node_id(hit: SettingsHit) -> NodeId {
    if hit == SettingsHit::None {
        return SETTINGS_ROOT_ID;
    }
    let key = format!("{hit:?}");
    fnv1a_64(0x20, &[key.as_bytes()])
}

/// Maps the `+` side of any Settings stepper pair to its canonical `-` hit so
/// composite `Role::SpinButton` nodes share a single deterministic `NodeId` and focus target.
pub const fn canonical_settings_focus_hit(hit: SettingsHit) -> SettingsHit {
    match hit {
        SettingsHit::ScrollPlus => SettingsHit::ScrollMinus,
        SettingsHit::OverlayTimeoutPlus => SettingsHit::OverlayTimeoutMinus,
        SettingsHit::AcBrightnessPlus => SettingsHit::AcBrightnessMinus,
        SettingsHit::BatteryBrightnessPlus => SettingsHit::BatteryBrightnessMinus,
        SettingsHit::MonitorMinPlus(i) => SettingsHit::MonitorMinMinus(i),
        SettingsHit::MonitorMaxPlus(i) => SettingsHit::MonitorMaxMinus(i),
        SettingsHit::MonitorExtMinBpPlus(i) => SettingsHit::MonitorExtMinBpMinus(i),
        SettingsHit::MonitorCalInputPlus(i) => SettingsHit::MonitorCalInputMinus(i),
        SettingsHit::MonitorCalOutputPlus(i) => SettingsHit::MonitorCalOutputMinus(i),
        SettingsHit::TimeRuleTimePlus(i) => SettingsHit::TimeRuleTimeMinus(i),
        SettingsHit::TimeRuleBrightPlus(i) => SettingsHit::TimeRuleBrightMinus(i),
        SettingsHit::TimeRuleMonitorPlus(i, m) => SettingsHit::TimeRuleMonitorMinus(i, m),
        SettingsHit::SunCalcLatPlus => SettingsHit::SunCalcLatMinus,
        SettingsHit::SunCalcLonPlus => SettingsHit::SunCalcLonMinus,
        SettingsHit::TimeWakeWindowPlus => SettingsHit::TimeWakeWindowMinus,
        SettingsHit::TimeIdleTimeoutPlus => SettingsHit::TimeIdleTimeoutMinus,
        SettingsHit::TimeIdleBrightnessPlus => SettingsHit::TimeIdleBrightnessMinus,
        SettingsHit::HotkeyPresetPlus(i) => SettingsHit::HotkeyPresetMinus(i),
        SettingsHit::HotkeyStepPlus => SettingsHit::HotkeyStepMinus,
        SettingsHit::SensorMinLuxPlus => SettingsHit::SensorMinLuxMinus,
        SettingsHit::SensorMaxLuxPlus => SettingsHit::SensorMaxLuxMinus,
        SettingsHit::SensorMinBrightPlus => SettingsHit::SensorMinBrightMinus,
        SettingsHit::SensorMaxBrightPlus => SettingsHit::SensorMaxBrightMinus,
        other => other,
    }
}

/// Returns the matching `+` `SettingsHit` for the `-` side of any Settings stepper pair.
pub const fn stepper_plus_for_minus(hit: SettingsHit) -> Option<SettingsHit> {
    match hit {
        SettingsHit::ScrollMinus => Some(SettingsHit::ScrollPlus),
        SettingsHit::OverlayTimeoutMinus => Some(SettingsHit::OverlayTimeoutPlus),
        SettingsHit::AcBrightnessMinus => Some(SettingsHit::AcBrightnessPlus),
        SettingsHit::BatteryBrightnessMinus => Some(SettingsHit::BatteryBrightnessPlus),
        SettingsHit::MonitorMinMinus(i) => Some(SettingsHit::MonitorMinPlus(i)),
        SettingsHit::MonitorMaxMinus(i) => Some(SettingsHit::MonitorMaxPlus(i)),
        SettingsHit::MonitorExtMinBpMinus(i) => Some(SettingsHit::MonitorExtMinBpPlus(i)),
        SettingsHit::MonitorCalInputMinus(i) => Some(SettingsHit::MonitorCalInputPlus(i)),
        SettingsHit::MonitorCalOutputMinus(i) => Some(SettingsHit::MonitorCalOutputPlus(i)),
        SettingsHit::TimeRuleTimeMinus(i) => Some(SettingsHit::TimeRuleTimePlus(i)),
        SettingsHit::TimeRuleBrightMinus(i) => Some(SettingsHit::TimeRuleBrightPlus(i)),
        SettingsHit::TimeRuleMonitorMinus(i, m) => Some(SettingsHit::TimeRuleMonitorPlus(i, m)),
        SettingsHit::SunCalcLatMinus => Some(SettingsHit::SunCalcLatPlus),
        SettingsHit::SunCalcLonMinus => Some(SettingsHit::SunCalcLonPlus),
        SettingsHit::TimeWakeWindowMinus => Some(SettingsHit::TimeWakeWindowPlus),
        SettingsHit::TimeIdleTimeoutMinus => Some(SettingsHit::TimeIdleTimeoutPlus),
        SettingsHit::TimeIdleBrightnessMinus => Some(SettingsHit::TimeIdleBrightnessPlus),
        SettingsHit::HotkeyPresetMinus(i) => Some(SettingsHit::HotkeyPresetPlus(i)),
        SettingsHit::HotkeyStepMinus => Some(SettingsHit::HotkeyStepPlus),
        SettingsHit::SensorMinLuxMinus => Some(SettingsHit::SensorMinLuxPlus),
        SettingsHit::SensorMaxLuxMinus => Some(SettingsHit::SensorMaxLuxPlus),
        SettingsHit::SensorMinBrightMinus => Some(SettingsHit::SensorMinBrightPlus),
        SettingsHit::SensorMaxBrightMinus => Some(SettingsHit::SensorMaxBrightPlus),
        _ => None,
    }
}

pub fn dip_rect_to_physical(r: D2D_RECT_F, scale: f64) -> Rect {
    Rect {
        x0: r.left as f64 * scale,
        y0: r.top as f64 * scale,
        x1: r.right as f64 * scale,
        y1: r.bottom as f64 * scale,
    }
}

fn union_rects(rects: &[D2D_RECT_F]) -> D2D_RECT_F {
    let mut out = D2D_RECT_F {
        left: f32::INFINITY,
        top: f32::INFINITY,
        right: f32::NEG_INFINITY,
        bottom: f32::NEG_INFINITY,
    };
    for r in rects {
        out.left = out.left.min(r.left);
        out.top = out.top.min(r.top);
        out.right = out.right.max(r.right);
        out.bottom = out.bottom.max(r.bottom);
    }
    if !out.left.is_finite() {
        return D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: 0.0,
            bottom: 0.0,
        };
    }
    out
}

fn display_name_for<'a>(m: &'a MonitorInfo, settings: &'a AppSettings) -> &'a str {
    settings
        .custom_names
        .get(&m.key)
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&m.name)
}

fn empty_state_text(reason: EmptyDisplayReason, strings: &PanelStrings) -> String {
    match reason {
        EmptyDisplayReason::NoDisplays => strings.no_monitors.to_string(),
        EmptyDisplayReason::NoCompatibleDisplays => format!(
            "{} {}",
            strings.no_compatible_displays, strings.empty_ddc_osd_hint
        ),
        EmptyDisplayReason::AllDisplaysHidden => strings.empty_all_hidden.to_string(),
    }
}

fn current_language_label<'a>(settings: &AppSettings, s: &'a PanelStrings) -> &'a str {
    if settings.language.eq_ignore_ascii_case("system") {
        s.language_system_label.as_ref()
    } else {
        tt_i18n::LANGUAGES
            .iter()
            .find(|l| l.code.eq_ignore_ascii_case(&settings.language))
            .map(|l| l.name)
            .unwrap_or(s.language_system_label.as_ref())
    }
}

fn cycling_button_value(
    hit: SettingsHit,
    settings: &AppSettings,
    monitors: &[MonitorInfo],
    s: &PanelStrings,
) -> Option<String> {
    match hit {
        SettingsHit::TaskbarPosCycle => {
            let v = match settings.override_taskbar_position.as_deref() {
                Some("bottom") => s.taskbar_bottom_label.as_ref(),
                Some("top") => s.taskbar_top_label.as_ref(),
                Some("left") => s.taskbar_left_label.as_ref(),
                Some("right") => s.taskbar_right_label.as_ref(),
                _ => s.taskbar_auto_label.as_ref(),
            };
            Some(v.to_string())
        }
        SettingsHit::TrayMiddleClickCycle => {
            let v = match settings.tray_middle_click_action {
                TrayMiddleClickAction::None => s.tray_middle_none_label.as_ref(),
                TrayMiddleClickAction::TogglePanel => s.tray_middle_toggle_label.as_ref(),
                TrayMiddleClickAction::SleepDisplays => s.tray_middle_sleep_label.as_ref(),
                TrayMiddleClickAction::RefreshMonitors => s.tray_middle_refresh_label.as_ref(),
            };
            Some(v.to_string())
        }
        SettingsHit::MonitorCycleVcp(i) => {
            let code = monitors
                .get(i)
                .and_then(|m| settings.user_vcp_overrides.get(&m.key).copied());
            Some(match code {
                Some(c) => format!("0x{c:02X}"),
                None => s.vcp_auto_label.to_string(),
            })
        }
        SettingsHit::TimeRuleCycleSun(i) => {
            let v = match settings
                .adjustment_times
                .get(i)
                .and_then(|r| r.sun_event.as_deref())
            {
                Some("sunrise") => s.sun_sunrise_label.as_ref(),
                Some("sunset") => s.sun_sunset_label.as_ref(),
                Some("goldenHour") => s.sun_golden_hour_label.as_ref(),
                Some("dusk") => s.sun_dusk_label.as_ref(),
                _ => s.sun_fixed_label.as_ref(),
            };
            Some(v.to_string())
        }
        SettingsHit::TimeSpeedCycle => {
            let v = match settings.adjustment_time_speed {
                ScheduleTransitionSpeed::Instant => s.speed_instant_label.as_ref(),
                ScheduleTransitionSpeed::Slow => s.speed_slow_label.as_ref(),
                ScheduleTransitionSpeed::Medium => s.speed_medium_label.as_ref(),
                ScheduleTransitionSpeed::Fast => s.speed_fast_label.as_ref(),
                ScheduleTransitionSpeed::VeryFast => s.speed_very_fast_label.as_ref(),
            };
            Some(v.to_string())
        }
        SettingsHit::TimePriorityCycle => {
            let v = match settings.automation_priority {
                AutomationPriority::LightSensorWithScheduleFallback => {
                    s.time_priority_sensor_fallback_label.as_ref()
                }
                AutomationPriority::ScheduleOverridesLightSensor => {
                    s.time_priority_schedule_first_label.as_ref()
                }
                AutomationPriority::ScheduleCapsLightSensor => {
                    s.time_priority_schedule_caps_label.as_ref()
                }
            };
            Some(v.to_string())
        }
        SettingsHit::HotkeyCycleAction(i) => {
            let action = settings
                .hotkeys
                .get(i)
                .map(|h| h.action.as_str())
                .unwrap_or("toggle_panel");
            Some(hotkey_action_label(action, s).to_string())
        }
        SettingsHit::HotkeyCycleTarget(i) => {
            let target = settings
                .hotkeys
                .get(i)
                .and_then(|h| h.target_monitor.as_deref());
            let v = match target {
                None => s.all_displays_label.as_ref(),
                Some(ACTIVE_MONITOR_TARGET) => s.active_monitor_label.as_ref(),
                Some(key) => monitors
                    .iter()
                    .find(|m| m.key == key || m.id == key)
                    .map(|m| display_name_for(m, settings))
                    .unwrap_or(key),
            };
            Some(v.to_string())
        }
        _ => None,
    }
}

struct StepperSpec {
    plus_hit: SettingsHit,
    label: String,
    value: f64,
    min: f64,
    max: f64,
    step: f64,
    value_text: Option<String>,
}

fn format_cycle_preset(levels: &[u8]) -> String {
    levels
        .iter()
        .map(|v| format!("{v}%"))
        .collect::<Vec<_>>()
        .join(" / ")
}

/// Returns `(min, max)` numeric bounds for the canonical `-` hit of any of the 18 Settings
/// composite steppers, for keyboard `VK_HOME` / `VK_END` handling.
pub fn stepper_bounds_for_minus(
    hit: SettingsHit,
    settings: &AppSettings,
    monitors: &[MonitorInfo],
    strings: &PanelStrings,
) -> Option<(f64, f64)> {
    stepper_spec_for_minus(hit, settings, monitors, strings).map(|spec| (spec.min, spec.max))
}

fn stepper_spec_for_minus(
    hit: SettingsHit,
    settings: &AppSettings,
    monitors: &[MonitorInfo],
    s: &PanelStrings,
) -> Option<StepperSpec> {
    let mon_name = |i: usize| -> String {
        monitors
            .get(i)
            .map(|m| display_name_for(m, settings).to_string())
            .unwrap_or_else(|| format!("{} {}", s.monitor_fallback_label, i + 1))
    };
    match hit {
        SettingsHit::ScrollMinus => Some(StepperSpec {
            plus_hit: SettingsHit::ScrollPlus,
            label: s.scroll_step_label.to_string(),
            value: settings.scroll_amount as f64,
            min: 1.0,
            max: 20.0,
            step: 1.0,
            value_text: None,
        }),
        SettingsHit::OverlayTimeoutMinus => Some(StepperSpec {
            plus_hit: SettingsHit::OverlayTimeoutPlus,
            label: s.overlay_timeout_label.to_string(),
            value: settings.overlay_timeout_ms as f64,
            min: 500.0,
            max: 10_000.0,
            step: 500.0,
            value_text: Some(format!(
                "{:.1}s",
                settings.overlay_timeout_ms as f64 / 1000.0
            )),
        }),
        SettingsHit::AcBrightnessMinus => Some(StepperSpec {
            plus_hit: SettingsHit::AcBrightnessPlus,
            label: s.ac_level_label.to_string(),
            value: settings.ac_brightness_level as f64,
            min: 0.0,
            max: 100.0,
            step: 5.0,
            value_text: Some(format!("{}%", settings.ac_brightness_level)),
        }),
        SettingsHit::BatteryBrightnessMinus => Some(StepperSpec {
            plus_hit: SettingsHit::BatteryBrightnessPlus,
            label: s.battery_level_label.to_string(),
            value: settings.battery_brightness_level as f64,
            min: 0.0,
            max: 100.0,
            step: 5.0,
            value_text: Some(format!("{}%", settings.battery_brightness_level)),
        }),
        SettingsHit::MonitorMinMinus(i) => {
            let (min, max) = monitors
                .get(i)
                .map(|m| resolve_remap(settings, m))
                .unwrap_or((0, 100));
            Some(StepperSpec {
                plus_hit: SettingsHit::MonitorMinPlus(i),
                label: format!("{} {}", mon_name(i), s.min_label),
                value: min as f64,
                min: 0.0,
                max: max as f64,
                step: 5.0,
                value_text: None,
            })
        }
        SettingsHit::MonitorMaxMinus(i) => {
            let (min, max) = monitors
                .get(i)
                .map(|m| resolve_remap(settings, m))
                .unwrap_or((0, 100));
            Some(StepperSpec {
                plus_hit: SettingsHit::MonitorMaxPlus(i),
                label: format!("{} {}", mon_name(i), s.max_label),
                value: max as f64,
                min: min as f64,
                max: 100.0,
                step: 5.0,
                value_text: None,
            })
        }
        SettingsHit::MonitorExtMinBpMinus(i) => {
            let bp = monitors
                .get(i)
                .and_then(|m| tt_core::resolve_extended_minimum_breakpoint(settings, m))
                .unwrap_or(tt_core::EXTENDED_MINIMUM_BREAKPOINT_DEFAULT);
            Some(StepperSpec {
                plus_hit: SettingsHit::MonitorExtMinBpPlus(i),
                label: format!("{} {}", mon_name(i), s.extend_min_bp_label),
                value: bp as f64,
                min: 1.0,
                max: tt_core::EXTENDED_MINIMUM_BREAKPOINT_MAX as f64,
                step: 5.0,
                value_text: Some(format!("{bp}%")),
            })
        }
        SettingsHit::MonitorCalInputMinus(i) => {
            let val = monitors
                .get(i)
                .and_then(|m| settings.calibration_points.get(&m.key))
                .and_then(|pts| pts.last())
                .map(|p| p.0)
                .unwrap_or(50.0);
            Some(StepperSpec {
                plus_hit: SettingsHit::MonitorCalInputPlus(i),
                label: format!("{} {} {}", mon_name(i), s.calibration_label, s.cal_in_label),
                value: val,
                min: 0.0,
                max: 100.0,
                step: 5.0,
                value_text: Some(format!("{val:.0}")),
            })
        }
        SettingsHit::MonitorCalOutputMinus(i) => {
            let val = monitors
                .get(i)
                .and_then(|m| settings.calibration_points.get(&m.key))
                .and_then(|pts| pts.last())
                .map(|p| p.1)
                .unwrap_or(50.0);
            Some(StepperSpec {
                plus_hit: SettingsHit::MonitorCalOutputPlus(i),
                label: format!(
                    "{} {} {}",
                    mon_name(i),
                    s.calibration_label,
                    s.cal_out_label
                ),
                value: val,
                min: 0.0,
                max: 100.0,
                step: 5.0,
                value_text: Some(format!("{val:.0}")),
            })
        }
        SettingsHit::TimeRuleTimeMinus(i) => {
            let rule = settings.adjustment_times.get(i);
            if let Some(r) = rule.filter(|r| r.sun_event.is_some()) {
                let offset_text = if r.offset_minutes == 0 {
                    "0m".to_string()
                } else {
                    format!("{:+}m", r.offset_minutes)
                };
                Some(StepperSpec {
                    plus_hit: SettingsHit::TimeRuleTimePlus(i),
                    label: format!("{} {} {}", s.time_rule_label, i + 1, s.time_offset_label),
                    value: r.offset_minutes as f64,
                    min: -120.0,
                    max: 120.0,
                    step: 5.0,
                    value_text: Some(offset_text),
                })
            } else {
                let time_str = rule.map(|r| r.time.as_str()).unwrap_or("08:00");
                let mins = tt_automation::scheduler::parse_time(time_str).unwrap_or(480);
                Some(StepperSpec {
                    plus_hit: SettingsHit::TimeRuleTimePlus(i),
                    label: format!("{} {} {}", s.time_rule_label, i + 1, s.time_label),
                    value: mins as f64,
                    min: 0.0,
                    max: 1435.0,
                    step: 5.0,
                    value_text: Some(time_str.to_string()),
                })
            }
        }
        SettingsHit::TimeRuleBrightMinus(i) => {
            let brightness = settings
                .adjustment_times
                .get(i)
                .map(|r| r.brightness)
                .unwrap_or(50);
            Some(StepperSpec {
                plus_hit: SettingsHit::TimeRuleBrightPlus(i),
                label: format!("{} {} {}", s.time_rule_label, i + 1, s.brightness_label),
                value: brightness as f64,
                min: 0.0,
                max: 100.0,
                step: 5.0,
                value_text: None,
            })
        }
        SettingsHit::TimeRuleMonitorMinus(i, mi) => {
            let default_b = settings
                .adjustment_times
                .get(i)
                .map(|r| r.brightness)
                .unwrap_or(50);
            let brightness = monitors
                .get(mi)
                .and_then(|m| {
                    settings.adjustment_times.get(i).and_then(|r| {
                        r.individual_monitors
                            .get(&m.key)
                            .or_else(|| r.individual_monitors.get(&m.id))
                            .copied()
                    })
                })
                .unwrap_or(default_b);
            Some(StepperSpec {
                plus_hit: SettingsHit::TimeRuleMonitorPlus(i, mi),
                label: format!(
                    "{} {} {} {}",
                    s.time_rule_label,
                    i + 1,
                    mon_name(mi),
                    s.brightness_label
                ),
                value: brightness as f64,
                min: 0.0,
                max: 100.0,
                step: 5.0,
                value_text: Some(format!("{brightness}%")),
            })
        }
        SettingsHit::SunCalcLatMinus => Some(StepperSpec {
            plus_hit: SettingsHit::SunCalcLatPlus,
            label: s.lat_label.to_string(),
            value: settings.suncalc_lat,
            min: -90.0,
            max: 90.0,
            step: 1.0,
            value_text: Some(format!("{:.2}°", settings.suncalc_lat)),
        }),
        SettingsHit::SunCalcLonMinus => Some(StepperSpec {
            plus_hit: SettingsHit::SunCalcLonPlus,
            label: s.lon_label.to_string(),
            value: settings.suncalc_lon,
            min: -180.0,
            max: 180.0,
            step: 1.0,
            value_text: Some(format!("{:.2}°", settings.suncalc_lon)),
        }),
        SettingsHit::TimeWakeWindowMinus => Some(StepperSpec {
            plus_hit: SettingsHit::TimeWakeWindowPlus,
            label: s.time_wake_window_label.to_string(),
            value: settings.wake_catchup_window_minutes as f64,
            min: 15.0,
            max: 240.0,
            step: 15.0,
            value_text: Some(format!("{}m", settings.wake_catchup_window_minutes)),
        }),
        SettingsHit::TimeIdleTimeoutMinus => Some(StepperSpec {
            plus_hit: SettingsHit::TimeIdleTimeoutPlus,
            label: s.time_idle_timeout_label.to_string(),
            value: settings.idle_timeout_minutes as f64,
            min: 1.0,
            max: 120.0,
            step: 1.0,
            value_text: Some(format!("{}m", settings.idle_timeout_minutes)),
        }),
        SettingsHit::TimeIdleBrightnessMinus => Some(StepperSpec {
            plus_hit: SettingsHit::TimeIdleBrightnessPlus,
            label: s.time_idle_bright_label.to_string(),
            value: settings.idle_brightness as f64,
            min: 0.0,
            max: 100.0,
            step: 5.0,
            value_text: Some(format!("{}%", settings.idle_brightness)),
        }),
        SettingsHit::HotkeyPresetMinus(i) => {
            let hk = settings.hotkeys.get(i);
            let action = hk.map(|h| h.action.as_str()).unwrap_or("set_brightness");
            match action {
                "set_brightness" => {
                    let val = hk.map(|h| h.brightness_value).unwrap_or(50);
                    Some(StepperSpec {
                        plus_hit: SettingsHit::HotkeyPresetPlus(i),
                        label: format!("{} {} {}", s.hotkey_label, i + 1, s.hotkey_preset_label),
                        value: val as f64,
                        min: 0.0,
                        max: 100.0,
                        step: 5.0,
                        value_text: None,
                    })
                }
                "set_input" => {
                    let code = hk.and_then(|h| h.input_code).unwrap_or(0x11);
                    Some(StepperSpec {
                        plus_hit: SettingsHit::HotkeyPresetPlus(i),
                        label: format!("{} {} {}", s.hotkey_label, i + 1, s.hotkey_preset_label),
                        value: code as f64,
                        min: 1.0,
                        max: 27.0,
                        step: 1.0,
                        value_text: Some(format_input_source_short(code)),
                    })
                }
                "set_vcp" => {
                    let code = hk.and_then(|h| h.vcp_code).unwrap_or(0x12);
                    let val = hk.and_then(|h| h.vcp_value).unwrap_or(50);
                    Some(StepperSpec {
                        plus_hit: SettingsHit::HotkeyPresetPlus(i),
                        label: format!("{} {} {}", s.hotkey_label, i + 1, s.hotkey_preset_label),
                        value: val as f64,
                        min: 0.0,
                        max: 100.0,
                        step: 5.0,
                        value_text: Some(format!("0x{code:02X}={val}")),
                    })
                }
                _ => {
                    let presets = hk.map(|h| h.cycle_presets.as_slice()).unwrap_or(&[]);
                    let idx = HOTKEY_CYCLE_PROFILES
                        .iter()
                        .position(|&p| p == presets)
                        .unwrap_or(0);
                    Some(StepperSpec {
                        plus_hit: SettingsHit::HotkeyPresetPlus(i),
                        label: format!("{} {} {}", s.hotkey_label, i + 1, s.hotkey_preset_label),
                        value: idx as f64,
                        min: 0.0,
                        max: (HOTKEY_CYCLE_PROFILES.len() - 1) as f64,
                        step: 1.0,
                        value_text: Some(format_cycle_preset(HOTKEY_CYCLE_PROFILES[idx])),
                    })
                }
            }
        }
        SettingsHit::HotkeyStepMinus => Some(StepperSpec {
            plus_hit: SettingsHit::HotkeyStepPlus,
            label: s.hotkey_step_label.to_string(),
            value: settings.hotkey_percent as f64,
            min: 1.0,
            max: 25.0,
            step: 1.0,
            value_text: None,
        }),
        SettingsHit::SensorMinLuxMinus => Some(StepperSpec {
            plus_hit: SettingsHit::SensorMinLuxPlus,
            label: s.min_lux_label.to_string(),
            value: settings.light_sensor.min_lux,
            min: 0.0,
            max: settings.light_sensor.max_lux,
            step: 25.0,
            value_text: None,
        }),
        SettingsHit::SensorMaxLuxMinus => Some(StepperSpec {
            plus_hit: SettingsHit::SensorMaxLuxPlus,
            label: s.max_lux_label.to_string(),
            value: settings.light_sensor.max_lux,
            min: settings.light_sensor.min_lux,
            max: 10_000.0,
            step: 50.0,
            value_text: None,
        }),
        SettingsHit::SensorMinBrightMinus => Some(StepperSpec {
            plus_hit: SettingsHit::SensorMinBrightPlus,
            label: s.min_bright_label.to_string(),
            value: settings.light_sensor.min_brightness as f64,
            min: 0.0,
            max: settings.light_sensor.max_brightness as f64,
            step: 5.0,
            value_text: None,
        }),
        SettingsHit::SensorMaxBrightMinus => Some(StepperSpec {
            plus_hit: SettingsHit::SensorMaxBrightPlus,
            label: s.max_bright_label.to_string(),
            value: settings.light_sensor.max_brightness as f64,
            min: settings.light_sensor.min_brightness as f64,
            max: 100.0,
            step: 5.0,
            value_text: None,
        }),
        _ => None,
    }
}

struct A11yTreeBuilder<H> {
    scale: f64,
    nodes: Vec<(NodeId, Node)>,
    root_children: Vec<NodeId>,
    node_map: HashMap<NodeId, H>,
}

impl<H> A11yTreeBuilder<H> {
    fn new(dpi: f32) -> Self {
        Self {
            scale: (dpi.max(96.0) / 96.0) as f64,
            nodes: Vec::new(),
            root_children: Vec::new(),
            node_map: HashMap::new(),
        }
    }

    #[inline]
    fn bounds(&self, r: D2D_RECT_F) -> Rect {
        dip_rect_to_physical(r, self.scale)
    }

    fn push_static(&mut self, id: NodeId, node: Node) {
        self.nodes.push((id, node));
        self.root_children.push(id);
    }

    fn push_node(&mut self, id: NodeId, node: Node) {
        self.nodes.push((id, node));
    }

    fn register_node(&mut self, id: NodeId, hit: H, node: Node) {
        self.nodes.push((id, node));
        self.node_map.insert(id, hit);
    }

    fn build_interactive_node(
        &self,
        role: Role,
        label: impl Into<Box<str>>,
        rect: D2D_RECT_F,
        toggled: Option<bool>,
        selected: Option<bool>,
        disabled: bool,
    ) -> Node {
        let mut n = Node::new(role);
        n.set_label(label);
        n.set_bounds(self.bounds(rect));
        if let Some(on) = toggled {
            n.set_toggled(if on { Toggled::True } else { Toggled::False });
        }
        if let Some(sel) = selected {
            n.set_selected(sel);
        }
        if disabled {
            n.set_disabled();
        }
        n.add_action(Action::Click);
        n.add_action(Action::Focus);
        n
    }

    #[allow(clippy::too_many_arguments)]
    fn push_interactive_into(
        &mut self,
        id: NodeId,
        hit: H,
        role: Role,
        label: impl Into<Box<str>>,
        rect: D2D_RECT_F,
        toggled: Option<bool>,
        disabled: bool,
        target_children: &mut Vec<NodeId>,
    ) {
        let n = self.build_interactive_node(role, label, rect, toggled, None, disabled);
        self.register_node(id, hit, n);
        target_children.push(id);
    }

    #[allow(clippy::too_many_arguments)]
    fn push_interactive(
        &mut self,
        id: NodeId,
        hit: H,
        role: Role,
        label: impl Into<Box<str>>,
        rect: D2D_RECT_F,
        toggled: Option<bool>,
        disabled: bool,
    ) {
        let n = self.build_interactive_node(role, label, rect, toggled, None, disabled);
        self.register_node(id, hit, n);
        self.root_children.push(id);
    }

    #[allow(clippy::too_many_arguments)]
    fn push_slider_into(
        &mut self,
        id: NodeId,
        hit: H,
        label: impl Into<Box<str>>,
        rect: D2D_RECT_F,
        value: f64,
        disabled: bool,
        target_children: &mut Vec<NodeId>,
    ) {
        let mut n = Node::new(Role::Slider);
        n.set_label(label);
        n.set_bounds(self.bounds(rect));
        n.set_min_numeric_value(0.0);
        n.set_max_numeric_value(100.0);
        n.set_numeric_value_step(1.0);
        n.set_numeric_value(value);
        if disabled {
            n.set_disabled();
        }
        n.add_action(Action::Focus);
        n.add_action(Action::SetValue);
        n.add_action(Action::Increment);
        n.add_action(Action::Decrement);
        self.register_node(id, hit, n);
        target_children.push(id);
    }

    fn finish(
        mut self,
        root_id: NodeId,
        label: impl Into<Box<str>>,
        language_tag: &str,
        width: f32,
        height: f32,
        focused_id: Option<NodeId>,
    ) -> (TreeUpdate, HashMap<NodeId, H>) {
        let mut root = Node::new(Role::Window);
        root.set_label(label);
        root.set_language(bcp47_language_tag(language_tag));
        root.set_bounds(self.bounds(D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: width,
            bottom: height,
        }));
        root.set_children(self.root_children);
        self.nodes.push((root_id, root));

        let focus = focused_id
            .filter(|id| self.node_map.contains_key(id))
            .unwrap_or(root_id);

        (
            TreeUpdate {
                nodes: self.nodes,
                tree: Some(Tree::new(root_id)),
                focus,
            },
            self.node_map,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub fn build_panel_tree_update(
    layout: &PanelLayout,
    monitors: &[MonitorInfo],
    settings: &AppSettings,
    worker_status: WorkerStatus,
    focused: &PanelHit,
    strings: &PanelStrings,
    ctx: &PanelA11yContext<'_>,
    dpi: f32,
) -> (TreeUpdate, HashMap<NodeId, PanelHit>) {
    let mut builder = A11yTreeBuilder::new(dpi);

    // Assertive alert for active panel banner message
    if let (Some(banner), Some(br)) = (ctx.banner, layout.banner_rect) {
        let mut alert = Node::new(Role::Alert);
        alert.set_label(banner.message.clone());
        alert.set_live(Live::Assertive);
        alert.set_bounds(builder.bounds(br));
        builder.push_static(PANEL_BANNER_ALERT_ID, alert);
    }

    // Banner buttons
    if let Some(r) = layout.banner_retry_rect {
        let hit = PanelHit::BannerRetry;
        builder.push_interactive(
            panel_hit_node_id(&hit),
            hit,
            Role::Button,
            strings.retry.as_ref(),
            r,
            None,
            false,
        );
    }
    if let Some(r) = layout.banner_reenable_rect {
        let hit = PanelHit::BannerReenableDdc;
        builder.push_interactive(
            panel_hit_node_id(&hit),
            hit,
            Role::Button,
            strings.reenable_ddc_label.as_ref(),
            r,
            None,
            false,
        );
    }
    if let Some(r) = layout.banner_dismiss_rect {
        let hit = PanelHit::BannerDismiss;
        builder.push_interactive(
            panel_hit_node_id(&hit),
            hit,
            Role::Button,
            strings.dismiss_label.as_ref(),
            r,
            None,
            false,
        );
    }

    // Monitor groups
    for row in &layout.rows {
        let monitor = monitors.iter().find(|m| m.id == row.monitor_id);
        let locked = monitor.is_some_and(|m| is_monitor_locked(m, settings));
        let mon_name = monitor
            .map(|m| display_name_for(m, settings))
            .unwrap_or(row.monitor_id.as_str());
        let group_id = panel_monitor_group_id(&row.monitor_id);
        let mut group_children = Vec::new();
        let mut group_rects = vec![row.name_rect, row.brightness_slider.hit];

        if let Some(r) = row.power_btn_rect {
            group_rects.push(r);
            let hit = PanelHit::PowerButton(row.monitor_id.clone());
            let on = monitor.map(|m| m.power_on).unwrap_or(true);
            builder.push_interactive_into(
                panel_hit_node_id(&hit),
                hit,
                Role::Switch,
                format!("{mon_name} {}", strings.feat_power_title),
                r,
                Some(on),
                locked,
                &mut group_children,
            );
        }

        if let Some(r) = row.features_toggle_rect {
            group_rects.push(r);
            let hit = PanelHit::FeaturesToggle(row.monitor_id.clone());
            let expanded = row.contrast_slider.is_some()
                || row.volume_slider.is_some()
                || row.sdr_slider.is_some()
                || !row.input_pills.is_empty();
            builder.push_interactive_into(
                panel_hit_node_id(&hit),
                hit,
                Role::Button,
                format!("{mon_name} {}", strings.nav_features),
                r,
                Some(expanded),
                false,
                &mut group_children,
            );
        }

        // Brightness slider
        {
            let hit = PanelHit::BrightnessSlider(row.monitor_id.clone());
            builder.push_slider_into(
                panel_hit_node_id(&hit),
                hit,
                format!("{mon_name} {}", strings.brightness_label),
                row.brightness_slider.hit,
                monitor
                    .map(|m| tt_core::effective_level(m, settings) as f64)
                    .unwrap_or(0.0),
                locked,
                &mut group_children,
            );
        }

        if let Some(cs) = row.contrast_slider {
            group_rects.push(cs.hit);
            let hit = PanelHit::ContrastSlider(row.monitor_id.clone());
            builder.push_slider_into(
                panel_hit_node_id(&hit),
                hit,
                format!("{mon_name} {}", strings.contrast_label),
                cs.hit,
                monitor.map(|m| m.contrast as f64).unwrap_or(0.0),
                locked,
                &mut group_children,
            );
        }

        if let Some(r) = row.mute_btn_rect {
            group_rects.push(r);
            let hit = PanelHit::MuteToggle(row.monitor_id.clone());
            let muted = monitor.map(|m| m.muted).unwrap_or(false);
            builder.push_interactive_into(
                panel_hit_node_id(&hit),
                hit,
                Role::Switch,
                format!("{mon_name} {}", strings.mute_label),
                r,
                Some(muted),
                locked,
                &mut group_children,
            );
        }

        if let Some(vs) = row.volume_slider {
            group_rects.push(vs.hit);
            let hit = PanelHit::VolumeSlider(row.monitor_id.clone());
            builder.push_slider_into(
                panel_hit_node_id(&hit),
                hit,
                format!("{mon_name} {}", strings.volume_label),
                vs.hit,
                monitor.map(|m| m.volume as f64).unwrap_or(0.0),
                locked,
                &mut group_children,
            );
        }

        if let Some(ss) = row.sdr_slider {
            group_rects.push(ss.hit);
            let hit = PanelHit::SdrSlider(row.monitor_id.clone());
            let sdr_pct = monitor
                .and_then(|m| m.sdr_white_level_nits)
                .map(tt_core::sdr_nits_to_percent)
                .unwrap_or(50);
            builder.push_slider_into(
                panel_hit_node_id(&hit),
                hit,
                format!("{mon_name} {}", strings.sdr_label),
                ss.hit,
                sdr_pct as f64,
                locked,
                &mut group_children,
            );
        }

        for pill in &row.input_pills {
            group_rects.push(pill.rect);
            let hit = PanelHit::InputButton(row.monitor_id.clone(), pill.code);
            let active = monitor.and_then(|m| m.current_input) == Some(pill.code);
            builder.push_interactive_into(
                panel_hit_node_id(&hit),
                hit,
                Role::Button,
                format!("{mon_name} {} {}", strings.inputs_label, pill.label),
                pill.rect,
                Some(active),
                locked,
                &mut group_children,
            );
        }

        let mut group = Node::new(Role::Group);
        group.set_label(mon_name);
        group.set_bounds(builder.bounds(union_rects(&group_rects)));
        group.set_children(group_children);
        builder.push_static(group_id, group);
    }

    if let Some(reason) = layout.empty_reason {
        let mut msg = Node::new(Role::Label);
        msg.set_label(empty_state_text(reason, strings));
        msg.set_bounds(builder.bounds(layout.viewport));
        builder.push_static(PANEL_EMPTY_MSG_ID, msg);
    }

    if let Some(r) = layout.empty_settings_rect {
        let hit = PanelHit::EmptyOpenSettings;
        builder.push_interactive(
            panel_hit_node_id(&hit),
            hit,
            Role::Button,
            strings.empty_open_settings_label.as_ref(),
            r,
            None,
            false,
        );
    }

    if let Some(r) = layout.empty_retry_rect {
        let hit = PanelHit::RetryButton;
        builder.push_interactive(
            panel_hit_node_id(&hit),
            hit,
            Role::Button,
            strings.retry.as_ref(),
            r,
            None,
            false,
        );
    }

    if let Some(r) = layout.empty_troubleshoot_rect {
        let hit = PanelHit::TroubleshootingLink;
        builder.push_interactive(
            panel_hit_node_id(&hit),
            hit,
            Role::Link,
            strings.troubleshooting_link_label.as_ref(),
            r,
            None,
            false,
        );
    }

    // Live worker status node
    {
        let mut status = Node::new(Role::Status);
        status.set_label(panel_footer_title(worker_status, strings));
        status.set_live(Live::Polite);
        status.set_bounds(builder.bounds(layout.footer_rect));
        builder.push_static(PANEL_STATUS_ID, status);
    }

    // Footer buttons
    let footer_buttons = [
        (
            PanelHit::FooterPowerButton,
            layout.power_btn,
            strings.sleep_tooltip.as_ref(),
            Role::Button,
            None,
        ),
        (
            PanelHit::LinkButton,
            layout.link_btn,
            strings.link_tooltip.as_ref(),
            Role::Switch,
            Some(settings.linked_levels),
        ),
        (
            PanelHit::RefreshButton,
            layout.refresh_btn,
            strings.refresh_tooltip.as_ref(),
            Role::Button,
            None,
        ),
        (
            PanelHit::SettingsButton,
            layout.settings_btn,
            strings.settings_tooltip.as_ref(),
            Role::Button,
            None,
        ),
    ];
    for (hit, r, label, role, toggled) in footer_buttons {
        builder.push_interactive(panel_hit_node_id(&hit), hit, role, label, r, toggled, false);
    }

    let focused_id = (*focused != PanelHit::None).then(|| panel_hit_node_id(focused));
    builder.finish(
        PANEL_ROOT_ID,
        strings.title.as_ref(),
        ctx.language_tag,
        layout.width,
        layout.height,
        focused_id,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_settings_tree_update(
    layout: &SettingsLayout,
    settings: &AppSettings,
    monitors: &[MonitorInfo],
    focused: SettingsHit,
    ctx: &SettingsA11yContext<'_>,
    strings: &PanelStrings,
    dpi: f32,
) -> (TreeUpdate, HashMap<NodeId, SettingsHit>) {
    let mut builder = A11yTreeBuilder::new(dpi);
    let mut tab_children: Vec<NodeId> = Vec::new();
    let mut lang_option_children: Vec<NodeId> = Vec::new();
    let mut lang_option_rects: Vec<D2D_RECT_F> = Vec::new();
    let mut monitors_empty_children: Vec<NodeId> = Vec::new();
    let mut monitors_empty_rects: Vec<D2D_RECT_F> = Vec::new();

    let has_monitors_empty =
        layout.active_tab == SettingsTab::Monitors && layout.monitors_empty_reason.is_some();

    let order = layout.focus_order(settings);
    let mut idx = 0;
    while idx < order.len() {
        let (hit, r) = order[idx];

        // Composite Role::SpinButton for every Settings stepper (single composite focus stop,
        // or defensive fallback if an adjacent `+` entry is ever present).
        if let Some(spec) = stepper_spec_for_minus(hit, settings, monitors, strings) {
            let (bounds_rect, advance) = if let Some(&(next_hit, next_r)) = order.get(idx + 1)
                && next_hit == spec.plus_hit
            {
                (union_rects(&[r, next_r]), 2)
            } else {
                (r, 1)
            };
            let id = settings_hit_node_id(hit);
            let mut n = Node::new(Role::SpinButton);
            n.set_label(spec.label);
            n.set_bounds(builder.bounds(bounds_rect));
            n.set_numeric_value(spec.value);
            n.set_min_numeric_value(spec.min);
            n.set_max_numeric_value(spec.max);
            n.set_numeric_value_step(spec.step);
            if let Some(vt) = spec.value_text {
                n.set_value(vt);
            }
            n.add_action(Action::Focus);
            n.add_action(Action::Increment);
            n.add_action(Action::Decrement);
            n.add_action(Action::SetValue);
            builder.register_node(id, hit, n);
            builder.root_children.push(id);
            idx += advance;
            continue;
        }

        let id = settings_hit_node_id(hit);
        let (role, label, toggled, selected) =
            describe_settings_hit(hit, layout.active_tab, settings, monitors, ctx, strings);
        let disabled = matches!(hit, SettingsHit::CheckOrApplyUpdate) && !ctx.update_action_enabled;
        let mut n = builder.build_interactive_node(role, label, r, toggled, selected, disabled);

        // Cycling button current value
        if let Some(val) = cycling_button_value(hit, settings, monitors, strings) {
            n.set_value(val);
        }

        match hit {
            SettingsHit::LanguageSelector => {
                n.set_value(current_language_label(settings, strings));
                n.set_expanded(ctx.language_dropdown_open);
            }
            SettingsHit::TimeRuleMonitorsToggle(i) => {
                let is_expanded = ctx.expanded_time_rules.is_some_and(|set| set.contains(&i));
                n.set_expanded(is_expanded);
            }
            SettingsHit::TimeRuleEditTime(i) => {
                if let Some(rule) = settings.adjustment_times.get(i) {
                    n.set_value(rule.time.as_str());
                }
            }
            SettingsHit::SunCalcEditCoords => {
                n.set_value(format!(
                    "{:.2}°, {:.2}°",
                    settings.suncalc_lat, settings.suncalc_lon
                ));
            }
            SettingsHit::HotkeyEditVcp(i) => {
                if let Some(hk) = settings.hotkeys.get(i) {
                    n.set_value(format!(
                        "0x{:02X}={}",
                        hk.vcp_code.unwrap_or(0x12),
                        hk.vcp_value.unwrap_or(50)
                    ));
                }
            }
            SettingsHit::HotkeyBadge(i) => {
                if ctx.capturing_hotkey == Some(i) {
                    n.set_value(strings.hotkey_press_keys_hint.as_ref());
                    n.set_description(strings.hotkey_esc_cancel_label.as_ref());
                } else {
                    let accel = settings
                        .hotkeys
                        .get(i)
                        .map(|h| h.accelerator.as_str())
                        .unwrap_or("");
                    let val = if accel.is_empty() {
                        strings.hotkey_click_to_bind_label.as_ref()
                    } else {
                        accel
                    };
                    n.set_value(val);
                    if let Some(warn) = ctx.hotkey_statuses.get(i).and_then(|st| st.warning_text())
                    {
                        n.set_description(warn);
                    }
                }
            }
            _ => {}
        }

        builder.register_node(id, hit, n);

        match hit {
            SettingsHit::Tab(_) => tab_children.push(id),
            SettingsHit::LanguageOption(_) => {
                lang_option_children.push(id);
                lang_option_rects.push(r);
            }
            SettingsHit::MonitorsRetry | SettingsHit::MonitorsTroubleshootingLink
                if has_monitors_empty =>
            {
                monitors_empty_children.push(id);
                monitors_empty_rects.push(r);
            }
            _ => builder.root_children.push(id),
        }
        idx += 1;
    }

    // Wrap LanguageOption children in a Role::ListBox placed right after LanguageSelector.
    if !lang_option_children.is_empty() {
        let mut listbox = Node::new(Role::ListBox);
        listbox.set_label(strings.language_label.as_ref());
        listbox.set_bounds(builder.bounds(union_rects(&lang_option_rects)));
        listbox.set_children(lang_option_children);
        builder.push_node(SETTINGS_LANGUAGE_LISTBOX_ID, listbox);
        let lang_sel_id = settings_hit_node_id(SettingsHit::LanguageSelector);
        if let Some(pos) = builder
            .root_children
            .iter()
            .position(|&cid| cid == lang_sel_id)
        {
            builder
                .root_children
                .insert(pos + 1, SETTINGS_LANGUAGE_LISTBOX_ID);
        } else {
            builder.root_children.push(SETTINGS_LANGUAGE_LISTBOX_ID);
        }
    }

    // Settings Monitors empty-state Group + Label alongside Retry & Troubleshooting link.
    if let (SettingsTab::Monitors, Some(reason)) = (layout.active_tab, layout.monitors_empty_reason)
    {
        let mut label = Node::new(Role::Label);
        label.set_label(empty_state_text(reason, strings));
        label.set_bounds(builder.bounds(layout.viewport));
        builder.push_node(SETTINGS_MONITORS_EMPTY_LABEL_ID, label);

        let mut group_children = Vec::with_capacity(1 + monitors_empty_children.len());
        group_children.push(SETTINGS_MONITORS_EMPTY_LABEL_ID);
        group_children.extend(monitors_empty_children);

        monitors_empty_rects.push(layout.viewport);
        let mut group = Node::new(Role::Group);
        group.set_label(strings.nav_monitors.as_ref());
        group.set_bounds(builder.bounds(union_rects(&monitors_empty_rects)));
        group.set_children(group_children);
        builder.push_static(SETTINGS_MONITORS_EMPTY_GROUP_ID, group);
    }

    // Assertive alert for Reset confirmation prompt.
    if ctx.reset_confirm_pending {
        let mut alert_rects = Vec::new();
        if let Some(r) = layout.reset_confirm_btn {
            alert_rects.push(r);
        }
        if let Some(r) = layout.reset_cancel_btn {
            alert_rects.push(r);
        }
        let bounds = if alert_rects.is_empty() {
            layout.viewport
        } else {
            union_rects(&alert_rects)
        };
        let mut alert = Node::new(Role::Alert);
        alert.set_label(strings.reset_confirm_prompt.as_ref());
        alert.set_live(Live::Assertive);
        alert.set_bounds(builder.bounds(bounds));
        builder.push_static(SETTINGS_RESET_ALERT_ID, alert);
    }

    // Assertive alerts for active hotkey capture instructions and hotkey registration conflicts.
    if layout.active_tab == SettingsTab::Hotkeys {
        if let Some(cap_idx) = ctx.capturing_hotkey {
            let bounds = layout
                .hotkey_rows
                .get(cap_idx)
                .map(|r| r.row)
                .unwrap_or(layout.viewport);
            let mut alert = Node::new(Role::Alert);
            alert.set_label(format!(
                "{}. {}",
                strings.hotkey_press_keys_hint, strings.hotkey_esc_cancel_label
            ));
            alert.set_live(Live::Assertive);
            alert.set_bounds(builder.bounds(bounds));
            builder.push_static(SETTINGS_HOTKEY_CAPTURE_ALERT_ID, alert);
        }
        for (i, status) in ctx.hotkey_statuses.iter().enumerate() {
            if ctx.capturing_hotkey == Some(i) {
                continue;
            }
            if let Some(warn) = status.warning_text() {
                let name = settings
                    .hotkeys
                    .get(i)
                    .map(|h| h.name.as_str())
                    .unwrap_or(strings.hotkey_label.as_ref());
                let bounds = layout
                    .hotkey_rows
                    .get(i)
                    .map(|r| r.conflict_text_rect)
                    .unwrap_or(layout.viewport);
                let id = settings_hotkey_conflict_alert_id(i);
                let mut alert = Node::new(Role::Alert);
                alert.set_label(format!("{name}: {warn}"));
                alert.set_live(Live::Assertive);
                alert.set_bounds(builder.bounds(bounds));
                builder.push_static(id, alert);
            }
        }
    }

    // Light Sensor live reading & polling summary (Role::Status, Live::Polite)
    // plus localized SensorError alert (Role::Alert, Live::Assertive).
    if layout.active_tab == SettingsTab::LightSensor {
        let card_top = layout.sensor_max_bright_minus.bottom + 14.0;
        let sensor_card = D2D_RECT_F {
            left: layout.content_left,
            top: card_top,
            right: layout.content_right,
            bottom: card_top + layout.sensor_card_h,
        };
        let reading_line =
            format_sensor_reading_line(ctx.current_lux, ctx.current_sensor_error, strings);
        let poll_summary = format_sensor_polling_summary(&settings.light_sensor, strings);
        let mut sensor_status = Node::new(Role::Status);
        sensor_status.set_label(format!("{reading_line}. {poll_summary}"));
        sensor_status.set_live(Live::Polite);
        sensor_status.set_bounds(builder.bounds(sensor_card));
        builder.push_static(SETTINGS_SENSOR_STATUS_ID, sensor_status);

        if let Some(err) = ctx.current_sensor_error {
            let mut sensor_alert = Node::new(Role::Alert);
            sensor_alert.set_label(format_sensor_error(err, strings));
            sensor_alert.set_live(Live::Assertive);
            sensor_alert.set_bounds(builder.bounds(sensor_card));
            builder.push_static(SETTINGS_SENSOR_ALERT_ID, sensor_alert);
        }
    }

    let mut tablist = Node::new(Role::TabList);
    tablist.set_label(strings.settings_tooltip.as_ref());
    tablist.set_bounds(builder.bounds(layout.sidebar_rect));
    tablist.set_children(tab_children);
    builder.push_node(SETTINGS_TABLIST_ID, tablist);
    builder.root_children.insert(0, SETTINGS_TABLIST_ID);

    // Live status node for routine update progress / save warnings / diagnostic report status
    {
        let mut status = Node::new(Role::Status);
        status.set_label(ctx.live_status_text);
        status.set_live(Live::Polite);
        status.set_bounds(builder.bounds(D2D_RECT_F {
            left: layout.content_left,
            top: layout.height - 52.0,
            right: layout.content_right,
            bottom: layout.height - 14.0,
        }));
        builder.push_static(SETTINGS_STATUS_ID, status);
    }

    let canonical_focus = canonical_settings_focus_hit(focused);
    let focused_id =
        (canonical_focus != SettingsHit::None).then(|| settings_hit_node_id(canonical_focus));
    builder.finish(
        SETTINGS_ROOT_ID,
        format!("{} — {}", strings.title, strings.settings_tooltip),
        ctx.language_tag,
        layout.width,
        layout.height,
        focused_id,
    )
}

fn describe_settings_hit(
    hit: SettingsHit,
    active_tab: SettingsTab,
    settings: &AppSettings,
    monitors: &[MonitorInfo],
    ctx: &SettingsA11yContext<'_>,
    s: &PanelStrings,
) -> (Role, String, Option<bool>, Option<bool>) {
    let mon_name = |i: usize| -> String {
        monitors
            .get(i)
            .map(|m| display_name_for(m, settings).to_string())
            .unwrap_or_else(|| format!("{} {}", s.monitor_fallback_label, i + 1))
    };
    let mon_key = |i: usize| -> Option<&str> { monitors.get(i).map(|m| m.key.as_str()) };
    match hit {
        SettingsHit::None => (Role::Unknown, String::new(), None, None),
        SettingsHit::Tab(tab) => (
            Role::Tab,
            tab.label(s).to_string(),
            None,
            Some(tab == active_tab),
        ),
        SettingsHit::DismissSettingsWarning => {
            (Role::Button, s.dismiss_label.to_string(), None, None)
        }
        SettingsHit::LanguageSelector => (Role::ComboBox, s.language_label.to_string(), None, None),
        SettingsHit::LanguageOption(i) => {
            let (label, selected) = if i == 0 {
                (
                    s.language_system_label.as_ref(),
                    settings.language.eq_ignore_ascii_case("system"),
                )
            } else if let Some(lang) = tt_i18n::LANGUAGES.get(i - 1) {
                (lang.name, settings.language.eq_ignore_ascii_case(lang.code))
            } else {
                (s.language_system_label.as_ref(), false)
            };
            (Role::ListBoxOption, label.to_string(), None, Some(selected))
        }
        SettingsHit::ThemeSystem => (
            Role::Button,
            format!("{}: {}", s.theme_label, s.theme_system_label),
            Some(settings.theme == ThemeMode::System),
            None,
        ),
        SettingsHit::ThemeDark => (
            Role::Button,
            format!("{}: {}", s.theme_label, s.theme_dark_label),
            Some(settings.theme == ThemeMode::Dark),
            None,
        ),
        SettingsHit::ThemeLight => (
            Role::Button,
            format!("{}: {}", s.theme_label, s.theme_light_label),
            Some(settings.theme == ThemeMode::Light),
            None,
        ),
        SettingsHit::BackdropMica => (
            Role::Button,
            format!("{}: {}", s.backdrop_label, s.backdrop_mica_label),
            Some(settings.backdrop == BackdropMode::Mica),
            None,
        ),
        SettingsHit::BackdropAcrylic => (
            Role::Button,
            format!("{}: {}", s.backdrop_label, s.backdrop_acrylic_label),
            Some(settings.backdrop == BackdropMode::Acrylic),
            None,
        ),
        SettingsHit::BackdropSolid => (
            Role::Button,
            format!("{}: {}", s.backdrop_label, s.backdrop_solid_label),
            Some(settings.backdrop == BackdropMode::Solid),
            None,
        ),
        SettingsHit::OverlayStyleWin11 => (
            Role::Button,
            format!("{}: {}", s.overlay_style_label, s.overlay_win11_label),
            Some(settings.overlay_style == OverlayStyle::Win11),
            None,
        ),
        SettingsHit::OverlayStyleClassic => (
            Role::Button,
            format!("{}: {}", s.overlay_style_label, s.overlay_classic_label),
            Some(settings.overlay_style == OverlayStyle::Classic),
            None,
        ),
        SettingsHit::TrayStyleSun => (
            Role::Button,
            format!("{}: {}", s.tray_style_label, s.tray_sun_label),
            Some(settings.tray_icon_style != "percent"),
            None,
        ),
        SettingsHit::TrayStylePercent => (
            Role::Button,
            format!("{}: {}", s.tray_style_label, s.tray_percent_label),
            Some(settings.tray_icon_style == "percent"),
            None,
        ),
        SettingsHit::SleepActionWindows => (
            Role::Button,
            format!("{}: {}", s.sleep_action_label, s.sleep_windows_label),
            Some(settings.sleep_action != "ddc"),
            None,
        ),
        SettingsHit::SleepActionDdc => (
            Role::Button,
            format!("{}: {}", s.sleep_action_label, s.sleep_ddc_label),
            Some(settings.sleep_action == "ddc"),
            None,
        ),
        SettingsHit::TaskbarPosCycle => (Role::Button, s.taskbar_pos_label.to_string(), None, None),
        SettingsHit::TaskbarScrollOff => (
            Role::Button,
            format!("{}: {}", s.taskbar_scroll_label, s.taskbar_scroll_off_label),
            Some(settings.taskbar_scroll_mode == TaskbarScrollMode::Off),
            None,
        ),
        SettingsHit::TaskbarScrollTrayOnly => (
            Role::Button,
            format!(
                "{}: {}",
                s.taskbar_scroll_label, s.taskbar_scroll_tray_label
            ),
            Some(settings.taskbar_scroll_mode == TaskbarScrollMode::TrayIconOnly),
            None,
        ),
        SettingsHit::TaskbarScrollFull => (
            Role::Button,
            format!(
                "{}: {}",
                s.taskbar_scroll_label, s.taskbar_scroll_full_label
            ),
            Some(settings.taskbar_scroll_mode == TaskbarScrollMode::FullTaskbar),
            None,
        ),
        SettingsHit::TrayMiddleClickCycle => (
            Role::Button,
            s.tray_middle_click_label.to_string(),
            None,
            None,
        ),
        SettingsHit::ToggleAutoLaunch => (
            Role::Switch,
            s.auto_launch_label.to_string(),
            Some(settings.auto_launch),
            None,
        ),
        SettingsHit::ToggleLinked => (
            Role::Switch,
            s.linked_brightness_label.to_string(),
            Some(settings.linked_levels),
            None,
        ),
        SettingsHit::TogglePercentage => (
            Role::Switch,
            s.show_percentage_label.to_string(),
            Some(settings.show_percentage),
            None,
        ),
        SettingsHit::ToggleCompactPanel => (
            Role::Switch,
            s.compact_panel_label.to_string(),
            Some(settings.compact_panel),
            None,
        ),
        SettingsHit::ToggleHideClosedLid => (
            Role::Switch,
            s.hide_closed_lid_label.to_string(),
            Some(settings.hide_closed_lid),
            None,
        ),
        SettingsHit::ToggleHardwareRendering => (
            Role::Switch,
            s.hardware_rendering_label.to_string(),
            Some(settings.hardware_rendering),
            None,
        ),
        SettingsHit::ToggleMock => (
            Role::Switch,
            s.use_mock_label.to_string(),
            Some(settings.use_mock_monitors),
            None,
        ),
        SettingsHit::ToggleInvertScroll => (
            Role::Switch,
            s.invert_scroll_label.to_string(),
            Some(settings.invert_scroll),
            None,
        ),
        SettingsHit::ToggleDisableOverlay => (
            Role::Switch,
            s.disable_overlay_label.to_string(),
            Some(settings.disable_overlay),
            None,
        ),
        SettingsHit::ToggleApplyBrightnessAtStartup => (
            Role::Switch,
            s.apply_brightness_startup_label.to_string(),
            Some(settings.apply_brightness_at_startup),
            None,
        ),
        SettingsHit::ToggleAutoApplyBrightness => (
            Role::Switch,
            s.auto_apply_brightness_label.to_string(),
            Some(settings.auto_apply_brightness),
            None,
        ),
        SettingsHit::ToggleSkipAutoApplyMonitor(i) => {
            let on = monitors.get(i).is_some_and(|m| {
                settings
                    .skip_auto_apply_displays
                    .iter()
                    .any(|k| k == &m.key || k == &m.id)
            });
            (
                Role::Switch,
                format!("{} {}", s.skip_auto_apply_label, mon_name(i)),
                Some(on),
                None,
            )
        }
        SettingsHit::ToggleAcBrightnessProfile => (
            Role::Switch,
            s.ac_profile_label.to_string(),
            Some(settings.ac_brightness_profile_enabled),
            None,
        ),
        SettingsHit::AcBrightnessMinus => (
            Role::Button,
            format!("{} {}", s.decrease_label, s.ac_level_label),
            None,
            None,
        ),
        SettingsHit::AcBrightnessPlus => (
            Role::Button,
            format!("{} {}", s.increase_label, s.ac_level_label),
            None,
            None,
        ),
        SettingsHit::ToggleBatteryBrightnessProfile => (
            Role::Switch,
            s.battery_profile_label.to_string(),
            Some(settings.battery_brightness_profile_enabled),
            None,
        ),
        SettingsHit::BatteryBrightnessMinus => (
            Role::Button,
            format!("{} {}", s.decrease_label, s.battery_level_label),
            None,
            None,
        ),
        SettingsHit::BatteryBrightnessPlus => (
            Role::Button,
            format!("{} {}", s.increase_label, s.battery_level_label),
            None,
            None,
        ),
        SettingsHit::ToggleSortByWindowsLayout => (
            Role::Switch,
            s.sort_by_layout_label.to_string(),
            Some(settings.sort_by_windows_layout),
            None,
        ),
        SettingsHit::MonitorDragHandle(i) => {
            (Role::Button, format!("Reorder {}", mon_name(i)), None, None)
        }
        SettingsHit::ScrollMinus => (
            Role::Button,
            format!("{} {}", s.decrease_label, s.scroll_step_label),
            None,
            None,
        ),
        SettingsHit::ScrollPlus => (
            Role::Button,
            format!("{} {}", s.increase_label, s.scroll_step_label),
            None,
            None,
        ),
        SettingsHit::OverlayTimeoutMinus => (
            Role::Button,
            format!("{} {}", s.decrease_label, s.overlay_timeout_label),
            None,
            None,
        ),
        SettingsHit::OverlayTimeoutPlus => (
            Role::Button,
            format!("{} {}", s.increase_label, s.overlay_timeout_label),
            None,
            None,
        ),
        SettingsHit::OpenSettingsFile => {
            (Role::Button, s.open_settings_label.to_string(), None, None)
        }
        SettingsHit::ResetSettings => {
            (Role::Button, s.reset_settings_label.to_string(), None, None)
        }
        SettingsHit::ConfirmResetSettings => {
            (Role::Button, s.confirm_reset_label.to_string(), None, None)
        }
        SettingsHit::CancelResetSettings => (Role::Button, s.cancel_label.to_string(), None, None),
        SettingsHit::GenerateReport => (
            Role::Button,
            s.generate_report_label.to_string(),
            None,
            None,
        ),
        SettingsHit::MonitorMoveUp(i) => (
            Role::Button,
            format!("{} {}", s.move_up_label, mon_name(i)),
            None,
            None,
        ),
        SettingsHit::MonitorMoveDown(i) => (
            Role::Button,
            format!("{} {}", s.move_down_label, mon_name(i)),
            None,
            None,
        ),
        SettingsHit::MonitorRename(i) => (
            Role::Button,
            format!("{} {}", s.rename_label, mon_name(i)),
            None,
            None,
        ),
        SettingsHit::MonitorCycleVcp(i) => (
            Role::Button,
            format!("{} {}", mon_name(i), s.vcp_code_label),
            None,
            None,
        ),
        SettingsHit::MonitorMinMinus(i) => (
            Role::Button,
            format!("{} {} {}", mon_name(i), s.decrease_label, s.min_label),
            None,
            None,
        ),
        SettingsHit::MonitorMinPlus(i) => (
            Role::Button,
            format!("{} {} {}", mon_name(i), s.increase_label, s.min_label),
            None,
            None,
        ),
        SettingsHit::MonitorMaxMinus(i) => (
            Role::Button,
            format!("{} {} {}", mon_name(i), s.decrease_label, s.max_label),
            None,
            None,
        ),
        SettingsHit::MonitorMaxPlus(i) => (
            Role::Button,
            format!("{} {} {}", mon_name(i), s.increase_label, s.max_label),
            None,
            None,
        ),
        SettingsHit::MonitorToggleHide(i) => {
            let on = mon_key(i)
                .map(|k| settings.hidden_displays.iter().any(|x| x == k))
                .unwrap_or(false);
            (
                Role::Switch,
                format!("{} {}", mon_name(i), s.hide_label),
                Some(on),
                None,
            )
        }
        SettingsHit::MonitorToggleDisableDdc(i) => {
            let on = mon_key(i)
                .map(|k| settings.disabled_ddc_displays.iter().any(|x| x == k))
                .unwrap_or(false);
            (
                Role::Switch,
                format!("{} {}", mon_name(i), s.ddc_off_label),
                Some(on),
                None,
            )
        }
        SettingsHit::MonitorToggleHdrSdr(i) => {
            let on = mon_key(i)
                .map(|k| settings.sdr_as_main_slider.iter().any(|x| x == k))
                .unwrap_or(false);
            (
                Role::Switch,
                format!("{} {}", mon_name(i), s.hdr_sdr_label),
                Some(on),
                None,
            )
        }
        SettingsHit::MonitorToggleGamma(i) => {
            let on = mon_key(i)
                .map(|k| settings.gamma_as_main_slider.iter().any(|x| x == k))
                .unwrap_or(false);
            (
                Role::Switch,
                format!("{} {}", mon_name(i), s.gamma_label),
                Some(on),
                None,
            )
        }
        SettingsHit::MonitorToggleExtendMin(i) => {
            let on = mon_key(i)
                .map(|k| settings.extend_minimum_displays.iter().any(|x| x == k))
                .unwrap_or(false);
            (
                Role::Switch,
                format!("{} {}", mon_name(i), s.extend_min_label),
                Some(on),
                None,
            )
        }
        SettingsHit::MonitorExtMinBpMinus(i) => (
            Role::Button,
            format!(
                "{} {} {}",
                mon_name(i),
                s.decrease_label,
                s.extend_min_bp_label
            ),
            None,
            None,
        ),
        SettingsHit::MonitorExtMinBpPlus(i) => (
            Role::Button,
            format!(
                "{} {} {}",
                mon_name(i),
                s.increase_label,
                s.extend_min_bp_label
            ),
            None,
            None,
        ),
        SettingsHit::MonitorCalAdd(i) => (
            Role::Button,
            format!(
                "{} {} {}",
                mon_name(i),
                s.calibration_label,
                s.cal_add_label
            ),
            None,
            None,
        ),
        SettingsHit::MonitorCalInputMinus(i) => (
            Role::Button,
            format!(
                "{} {} {} {}",
                mon_name(i),
                s.decrease_label,
                s.calibration_label,
                s.cal_in_label
            ),
            None,
            None,
        ),
        SettingsHit::MonitorCalInputPlus(i) => (
            Role::Button,
            format!(
                "{} {} {} {}",
                mon_name(i),
                s.increase_label,
                s.calibration_label,
                s.cal_in_label
            ),
            None,
            None,
        ),
        SettingsHit::MonitorCalOutputMinus(i) => (
            Role::Button,
            format!(
                "{} {} {} {}",
                mon_name(i),
                s.decrease_label,
                s.calibration_label,
                s.cal_out_label
            ),
            None,
            None,
        ),
        SettingsHit::MonitorCalOutputPlus(i) => (
            Role::Button,
            format!(
                "{} {} {} {}",
                mon_name(i),
                s.increase_label,
                s.calibration_label,
                s.cal_out_label
            ),
            None,
            None,
        ),
        SettingsHit::MonitorCalRemove(i) => (
            Role::Button,
            format!("{} {} remove", mon_name(i), s.calibration_label),
            None,
            None,
        ),
        SettingsHit::MonitorCalReset(i) => (
            Role::Button,
            format!(
                "{} {} {}",
                mon_name(i),
                s.calibration_label,
                s.cal_reset_label
            ),
            None,
            None,
        ),
        SettingsHit::MonitorClearQuarantine(i) => (
            Role::Button,
            format!("{} {}", mon_name(i), s.reenable_ddc_label),
            None,
            None,
        ),
        SettingsHit::ToggleFeatureContrast => (
            Role::Switch,
            s.feat_contrast_title.to_string(),
            Some(settings.enable_contrast),
            None,
        ),
        SettingsHit::ToggleFeatureVolume => (
            Role::Switch,
            s.feat_volume_title.to_string(),
            Some(settings.enable_volume),
            None,
        ),
        SettingsHit::ToggleFeatureInput => (
            Role::Switch,
            s.feat_input_title.to_string(),
            Some(settings.enable_input_switch),
            None,
        ),
        SettingsHit::ToggleFeaturePower => (
            Role::Switch,
            s.feat_power_title.to_string(),
            Some(settings.enable_power),
            None,
        ),
        SettingsHit::ToggleCheckCurrentValues => (
            Role::Switch,
            s.feat_check_current_title.to_string(),
            Some(settings.check_current_values),
            None,
        ),
        SettingsHit::TimeRuleTimeMinus(i) => (
            Role::Button,
            format!(
                "{} {} {} {}",
                s.time_rule_label,
                i + 1,
                s.decrease_label,
                s.time_label
            ),
            None,
            None,
        ),
        SettingsHit::TimeRuleTimePlus(i) => (
            Role::Button,
            format!(
                "{} {} {} {}",
                s.time_rule_label,
                i + 1,
                s.increase_label,
                s.time_label
            ),
            None,
            None,
        ),
        SettingsHit::TimeRuleBrightMinus(i) => (
            Role::Button,
            format!(
                "{} {} {} {}",
                s.time_rule_label,
                i + 1,
                s.decrease_label,
                s.brightness_label
            ),
            None,
            None,
        ),
        SettingsHit::TimeRuleBrightPlus(i) => (
            Role::Button,
            format!(
                "{} {} {} {}",
                s.time_rule_label,
                i + 1,
                s.increase_label,
                s.brightness_label
            ),
            None,
            None,
        ),
        SettingsHit::TimeRuleEditTime(i) => (
            Role::Button,
            format!("{} {} {}", s.time_rule_label, i + 1, s.time_edit_label),
            None,
            None,
        ),
        SettingsHit::TimeRuleCycleSun(i) => (
            Role::Button,
            format!("{} {} {}", s.time_rule_label, i + 1, s.solar_trigger_label),
            None,
            None,
        ),
        SettingsHit::TimeRuleMonitorsToggle(i) => (
            Role::Button,
            format!("{} {} {}", s.time_rule_label, i + 1, s.time_monitors_label),
            None,
            None,
        ),
        SettingsHit::TimeRuleMonitorMinus(i, mi) => (
            Role::Button,
            format!(
                "{} {} {} {} {}",
                s.time_rule_label,
                i + 1,
                mon_name(mi),
                s.decrease_label,
                s.brightness_label
            ),
            None,
            None,
        ),
        SettingsHit::TimeRuleMonitorPlus(i, mi) => (
            Role::Button,
            format!(
                "{} {} {} {} {}",
                s.time_rule_label,
                i + 1,
                mon_name(mi),
                s.increase_label,
                s.brightness_label
            ),
            None,
            None,
        ),
        SettingsHit::TimeRuleMonitorReset(i, mi) => (
            Role::Button,
            format!(
                "{} {} {} {}",
                s.time_rule_label,
                i + 1,
                mon_name(mi),
                s.reset_settings_label
            ),
            None,
            None,
        ),
        SettingsHit::TimeRuleToggle(i) => (
            Role::Switch,
            format!("{} {} {}", s.time_rule_label, i + 1, s.enabled_label),
            settings.adjustment_times.get(i).map(|r| r.enabled),
            None,
        ),
        SettingsHit::TimeRuleRemove(i) => (
            Role::Button,
            format!("{} {}", s.remove_time_label, i + 1),
            None,
            None,
        ),
        SettingsHit::TimeRuleAdd => (Role::Button, s.add_rule_label.to_string(), None, None),
        SettingsHit::SunCalcLatMinus => (
            Role::Button,
            format!("{} {}", s.decrease_label, s.lat_label),
            None,
            None,
        ),
        SettingsHit::SunCalcLatPlus => (
            Role::Button,
            format!("{} {}", s.increase_label, s.lat_label),
            None,
            None,
        ),
        SettingsHit::SunCalcLonMinus => (
            Role::Button,
            format!("{} {}", s.decrease_label, s.lon_label),
            None,
            None,
        ),
        SettingsHit::SunCalcLonPlus => (
            Role::Button,
            format!("{} {}", s.increase_label, s.lon_label),
            None,
            None,
        ),
        SettingsHit::SunCalcEditCoords => (
            Role::Button,
            s.sun_coords_edit_label.to_string(),
            None,
            None,
        ),
        SettingsHit::TimeSpeedCycle => (
            Role::Button,
            s.time_transition_label.to_string(),
            None,
            None,
        ),
        SettingsHit::TimeToggleAnimate => (
            Role::Switch,
            s.time_animate_label.to_string(),
            Some(settings.adjustment_time_animate),
            None,
        ),
        SettingsHit::TimeToggleStartupCheck => (
            Role::Switch,
            s.time_startup_check_label.to_string(),
            Some(settings.check_time_at_startup),
            None,
        ),
        SettingsHit::TimeToggleWakeCatchup => (
            Role::Switch,
            s.time_wake_catchup_label.to_string(),
            Some(settings.check_time_at_startup_after_sleep),
            None,
        ),
        SettingsHit::TimeWakeWindowMinus => (
            Role::Button,
            format!("{} {}", s.decrease_label, s.time_wake_window_label),
            None,
            None,
        ),
        SettingsHit::TimeWakeWindowPlus => (
            Role::Button,
            format!("{} {}", s.increase_label, s.time_wake_window_label),
            None,
            None,
        ),
        SettingsHit::TimePriorityCycle => (
            Role::Button,
            s.time_sensor_mode_label.to_string(),
            None,
            None,
        ),
        SettingsHit::TimeToggleIdleDetection => (
            Role::Switch,
            s.time_idle_enable_label.to_string(),
            Some(settings.idle_detection_enabled),
            None,
        ),
        SettingsHit::TimeIdleTimeoutMinus => (
            Role::Button,
            format!("{} {}", s.decrease_label, s.time_idle_timeout_label),
            None,
            None,
        ),
        SettingsHit::TimeIdleTimeoutPlus => (
            Role::Button,
            format!("{} {}", s.increase_label, s.time_idle_timeout_label),
            None,
            None,
        ),
        SettingsHit::TimeIdleBrightnessMinus => (
            Role::Button,
            format!("{} {}", s.decrease_label, s.time_idle_bright_label),
            None,
            None,
        ),
        SettingsHit::TimeIdleBrightnessPlus => (
            Role::Button,
            format!("{} {}", s.increase_label, s.time_idle_bright_label),
            None,
            None,
        ),
        SettingsHit::TimeToggleIdleBlockFullscreen => (
            Role::Switch,
            s.time_idle_fs_label.to_string(),
            Some(settings.idle_block_fullscreen),
            None,
        ),
        SettingsHit::TimeToggleIdleBlockMedia => (
            Role::Switch,
            s.time_idle_media_label.to_string(),
            Some(settings.idle_block_media),
            None,
        ),
        SettingsHit::TimeTogglePauseFullscreen => (
            Role::Switch,
            s.time_pause_fs_label.to_string(),
            Some(settings.pause_automation_in_fullscreen),
            None,
        ),
        SettingsHit::HotkeyBadge(i) => {
            let name = settings
                .hotkeys
                .get(i)
                .map(|h| h.name.as_str())
                .unwrap_or(s.hotkey_label.as_ref());
            (
                Role::Button,
                format!("{}: {name}", s.hotkey_label),
                None,
                None,
            )
        }
        SettingsHit::HotkeyToggle(i) => (
            Role::Switch,
            format!("{} {} {}", s.hotkey_label, i + 1, s.enabled_label),
            settings.hotkeys.get(i).map(|h| h.enabled),
            None,
        ),
        SettingsHit::HotkeyCycleAction(i) => (
            Role::Button,
            format!("{} {} {}", s.hotkey_label, i + 1, s.hotkey_action_label),
            None,
            None,
        ),
        SettingsHit::HotkeyCycleTarget(i) => (
            Role::Button,
            format!("{} {} {}", s.hotkey_label, i + 1, s.hotkey_target_label),
            None,
            None,
        ),
        SettingsHit::HotkeyPresetMinus(i) => (
            Role::Button,
            format!(
                "{} {} {} {}",
                s.hotkey_label,
                i + 1,
                s.decrease_label,
                s.hotkey_preset_label
            ),
            None,
            None,
        ),
        SettingsHit::HotkeyEditVcp(i) => (
            Role::Button,
            format!("{} {} {}", s.hotkey_label, i + 1, s.hotkey_vcp_edit_label),
            None,
            None,
        ),
        SettingsHit::HotkeyPresetPlus(i) => (
            Role::Button,
            format!(
                "{} {} {} {}",
                s.hotkey_label,
                i + 1,
                s.increase_label,
                s.hotkey_preset_label
            ),
            None,
            None,
        ),
        SettingsHit::HotkeyRemove(i) => (
            Role::Button,
            format!("{} {}", s.hotkey_remove_label, i + 1),
            None,
            None,
        ),
        SettingsHit::HotkeyAdd => (Role::Button, s.add_hotkey_label.to_string(), None, None),
        SettingsHit::HotkeyStepMinus => (
            Role::Button,
            format!("{} {}", s.decrease_label, s.hotkey_step_label),
            None,
            None,
        ),
        SettingsHit::HotkeyStepPlus => (
            Role::Button,
            format!("{} {}", s.increase_label, s.hotkey_step_label),
            None,
            None,
        ),
        SettingsHit::ToggleHotkeysBreakLinked => (
            Role::Switch,
            s.hotkeys_break_linked_label.to_string(),
            Some(settings.hotkeys_break_linked_levels),
            None,
        ),
        SettingsHit::ToggleLightSensor => (
            Role::Switch,
            s.enable_sensor_label.to_string(),
            Some(settings.light_sensor.enabled),
            None,
        ),
        SettingsHit::SensorSourceWindows => (
            Role::Button,
            format!("{}: {}", s.sensor_source_label, s.sensor_windows_label),
            Some(settings.light_sensor.source != "fake"),
            None,
        ),
        SettingsHit::SensorSourceFake => (
            Role::Button,
            format!("{}: {}", s.sensor_source_label, s.sensor_fake_label),
            Some(settings.light_sensor.source == "fake"),
            None,
        ),
        SettingsHit::SensorMinLuxMinus => (
            Role::Button,
            format!("{} {}", s.decrease_label, s.min_lux_label),
            None,
            None,
        ),
        SettingsHit::SensorMinLuxPlus => (
            Role::Button,
            format!("{} {}", s.increase_label, s.min_lux_label),
            None,
            None,
        ),
        SettingsHit::SensorMaxLuxMinus => (
            Role::Button,
            format!("{} {}", s.decrease_label, s.max_lux_label),
            None,
            None,
        ),
        SettingsHit::SensorMaxLuxPlus => (
            Role::Button,
            format!("{} {}", s.increase_label, s.max_lux_label),
            None,
            None,
        ),
        SettingsHit::SensorMinBrightMinus => (
            Role::Button,
            format!("{} {}", s.decrease_label, s.min_bright_label),
            None,
            None,
        ),
        SettingsHit::SensorMinBrightPlus => (
            Role::Button,
            format!("{} {}", s.increase_label, s.min_bright_label),
            None,
            None,
        ),
        SettingsHit::SensorMaxBrightMinus => (
            Role::Button,
            format!("{} {}", s.decrease_label, s.max_bright_label),
            None,
            None,
        ),
        SettingsHit::SensorMaxBrightPlus => (
            Role::Button,
            format!("{} {}", s.increase_label, s.max_bright_label),
            None,
            None,
        ),
        SettingsHit::MonitorsRetry => (Role::Button, s.retry.to_string(), None, None),
        SettingsHit::MonitorsTroubleshootingLink => (
            Role::Link,
            s.troubleshooting_link_label.to_string(),
            None,
            None,
        ),
        SettingsHit::AboutGitHubLink => (
            Role::Link,
            "github.com/ID-VerNe/twinkle-tray-rs".to_string(),
            None,
            None,
        ),
        SettingsHit::AboutTroubleshootingLink => (
            Role::Link,
            s.troubleshooting_link_label.to_string(),
            None,
            None,
        ),
        SettingsHit::AboutShowIntro => (
            Role::Button,
            s.about_show_intro_label.to_string(),
            None,
            None,
        ),
        SettingsHit::CheckOrApplyUpdate => {
            let label = if ctx.update_button_label.is_empty() {
                s.check_updates_label.to_string()
            } else {
                ctx.update_button_label.to_string()
            };
            (Role::Button, label, None, None)
        }
        SettingsHit::CloseButton => (Role::Button, s.close_label.to_string(), None, None),
    }
}

pub fn build_intro_tree_update(
    layout: &IntroLayout,
    strings: &PanelStrings,
    focused: IntroHit,
    language_tag: &str,
    dpi: f32,
) -> (TreeUpdate, HashMap<NodeId, IntroHit>) {
    let mut builder = A11yTreeBuilder::new(dpi);

    {
        let mut desc = Node::new(Role::Label);
        desc.set_label(format!(
            "{} {}",
            strings.intro_instructions, strings.intro_diagram_caption
        ));
        desc.set_bounds(builder.bounds(layout.instructions_rect));
        builder.push_static(INTRO_DESC_ID, desc);
    }

    for (hit, r, label) in [
        (
            IntroHit::OpenPanel,
            layout.open_panel_btn,
            strings.intro_open_panel_label.as_ref(),
        ),
        (
            IntroHit::Dismiss,
            layout.dismiss_btn,
            strings.intro_got_it_label.as_ref(),
        ),
    ] {
        builder.push_interactive(
            intro_hit_node_id(hit),
            hit,
            Role::Button,
            label,
            r,
            None,
            false,
        );
    }

    let focused_id = (focused != IntroHit::None).then(|| intro_hit_node_id(focused));
    builder.finish(
        INTRO_ROOT_ID,
        strings.intro_title.as_ref(),
        language_tag,
        layout.width,
        layout.height,
        focused_id,
    )
}

pub fn build_overlay_tree_update(
    monitors: &[MonitorInfo],
    settings: &AppSettings,
    ctx: &OverlayA11yContext<'_>,
    width_dip: f32,
    height_dip: f32,
    dpi: f32,
) -> TreeUpdate {
    let scale = (dpi.max(96.0) / 96.0) as f64;
    let bounds = dip_rect_to_physical(
        D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: width_dip,
            bottom: height_dip,
        },
        scale,
    );
    let summary = if monitors.is_empty() {
        ctx.strings.brightness_label.to_string()
    } else {
        monitors
            .iter()
            .map(|m| {
                format!(
                    "{}: {}%",
                    display_name_for(m, settings),
                    tt_core::effective_level(m, settings)
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };

    let mut status = Node::new(Role::Status);
    status.set_label(summary);
    status.set_live(Live::Polite);
    status.set_bounds(bounds);

    let mut root = Node::new(Role::Window);
    root.set_label(ctx.strings.overlay_title.as_ref());
    root.set_language(bcp47_language_tag(ctx.language_tag));
    root.set_bounds(bounds);
    root.set_children(vec![OVERLAY_STATUS_ID]);

    TreeUpdate {
        nodes: vec![(OVERLAY_STATUS_ID, status), (OVERLAY_ROOT_ID, root)],
        tree: Some(Tree::new(OVERLAY_ROOT_ID)),
        focus: OVERLAY_ROOT_ID,
    }
}

pub fn settings_tab_selected_fixup(update: &mut TreeUpdate, active_tab: SettingsTab) {
    let active_id = settings_hit_node_id(SettingsHit::Tab(active_tab));
    for (id, node) in &mut update.nodes {
        if node.role() == Role::Tab {
            node.set_selected(*id == active_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use tt_core::{AdjustmentTimeRule, HotkeyBinding};

    use super::*;
    use crate::renderer::{
        BannerSeverity, PanelLayout, SettingsLayout, PANEL_WIDTH_DIP, SETTINGS_HEIGHT_DIP,
        SETTINGS_WIDTH_DIP,
    };

    fn find_node(update: &TreeUpdate, id: NodeId) -> &Node {
        update
            .nodes
            .iter()
            .find(|(nid, _)| *nid == id)
            .map(|(_, n)| n)
            .expect("node should exist")
    }

    #[test]
    fn window_kind_round_trips_through_wparam() {
        for kind in [
            A11yWindowKind::Panel,
            A11yWindowKind::Overlay,
            A11yWindowKind::Settings,
            A11yWindowKind::Intro,
        ] {
            let wp = kind.to_wparam();
            assert_eq!(A11yWindowKind::from_wparam(wp), Some(kind));
        }
        assert_eq!(A11yWindowKind::from_wparam(WPARAM(99)), None);
        assert_ne!(
            A11yWindowKind::Settings.to_wparam().0,
            A11yWindowKind::Overlay.to_wparam().0
        );
    }

    #[test]
    fn dirty_flags_coalesce_and_clear_per_window() {
        let mut flags = A11yDirtyFlags::default();
        assert!(flags.mark_dirty(A11yWindowKind::Panel));
        assert!(!flags.mark_dirty(A11yWindowKind::Panel));
        assert!(flags.is_dirty(A11yWindowKind::Panel));
        assert!(!flags.is_dirty(A11yWindowKind::Settings));
        assert!(flags.mark_dirty(A11yWindowKind::Settings));
        assert!(flags.take_dirty(A11yWindowKind::Panel));
        assert!(!flags.is_dirty(A11yWindowKind::Panel));
        assert!(!flags.take_dirty(A11yWindowKind::Panel));
        assert!(flags.is_dirty(A11yWindowKind::Settings));
        assert!(flags.mark_dirty(A11yWindowKind::Panel));
    }

    #[test]
    fn should_run_a11y_refresh_gates_on_dirty_flag_and_activation_marker() {
        let mut flags = A11yDirtyFlags::default();

        // Clean + non-activation message is skipped (prevents duplicate rebuild after immediate sync).
        assert!(!should_run_a11y_refresh(
            &mut flags,
            A11yWindowKind::Panel,
            0
        ));

        // Dirty + non-activation message runs once and clears the dirty flag.
        assert!(flags.mark_dirty(A11yWindowKind::Panel));
        assert!(should_run_a11y_refresh(
            &mut flags,
            A11yWindowKind::Panel,
            0
        ));
        assert!(!flags.is_dirty(A11yWindowKind::Panel));
        assert!(!should_run_a11y_refresh(
            &mut flags,
            A11yWindowKind::Panel,
            0
        ));

        // Clean + activation marker always runs so initial WM_GETOBJECT attachment populates full tree.
        assert_eq!(
            DeferredActivationHandler::activation_lparam().0,
            A11Y_REFRESH_ACTIVATION
        );
        assert_ne!(A11Y_REFRESH_ACTIVATION, 0);
        assert!(should_run_a11y_refresh(
            &mut flags,
            A11yWindowKind::Settings,
            DeferredActivationHandler::activation_lparam().0,
        ));
        assert!(!flags.is_dirty(A11yWindowKind::Settings));

        // Dirty + activation marker runs and also clears the dirty bit so a queued LPARAM(0) is skipped.
        assert!(flags.mark_dirty(A11yWindowKind::Intro));
        assert!(should_run_a11y_refresh(
            &mut flags,
            A11yWindowKind::Intro,
            A11Y_REFRESH_ACTIVATION,
        ));
        assert!(!flags.is_dirty(A11yWindowKind::Intro));
        assert!(!should_run_a11y_refresh(
            &mut flags,
            A11yWindowKind::Intro,
            0
        ));
    }

    #[test]
    fn simulated_show_hover_and_timer_burst_reduces_uia_rebuilds() {
        let mut flags = A11yDirtyFlags::default();
        let mut rebuilds = 0usize;

        // 100 show/render actions that paint immediately and call sync_*_a11y() (taking dirty flag):
        for _ in 0..100 {
            let _ = flags.take_dirty(A11yWindowKind::Panel);
            rebuilds += 1;
            // Any stale queued LPARAM(0) refresh on the next message-loop turn is skipped.
            if should_run_a11y_refresh(&mut flags, A11yWindowKind::Panel, 0) {
                rebuilds += 1;
            }
        }
        // 100 hover toggles (visual-only invalidation, never marks UIA dirty):
        for _ in 0..100 {
            if should_run_a11y_refresh(&mut flags, A11yWindowKind::Panel, 0) {
                rebuilds += 1;
            }
        }
        // 60 1 Hz memory timer ticks (visual-only invalidation, never marks UIA dirty):
        for _ in 0..60 {
            if should_run_a11y_refresh(&mut flags, A11yWindowKind::Settings, 0) {
                rebuilds += 1;
            }
        }

        assert_eq!(rebuilds, 100);
    }

    #[test]
    fn bcp47_normalizes_all_bundled_locales_and_sets_root_language() {
        for info in tt_i18n::LANGUAGES {
            let tag = bcp47_language_tag(info.code);
            assert!(!tag.contains('_'), "underscore left in {tag}");
            assert!(!tag.is_empty());
        }
        assert_eq!(bcp47_language_tag("zh_Hans"), "zh-Hans");

        let mut handler = DeferredActivationHandler::new(
            SETTINGS_ROOT_ID,
            "Settings",
            "zh_Hans",
            0,
            0,
            A11yWindowKind::Settings,
        );
        assert_eq!(handler.window_kind(), A11yWindowKind::Settings);
        let init = handler.request_initial_tree().expect("initial tree");
        assert_eq!(
            find_node(&init, SETTINGS_ROOT_ID).language(),
            Some("zh-Hans")
        );
    }

    #[test]
    fn node_ids_are_deterministic_and_independent_of_vector_index() {
        let id_a = panel_hit_node_id(&PanelHit::BrightnessSlider("DISPLAY\\DEL001\\1".into()));
        let id_b = panel_hit_node_id(&PanelHit::BrightnessSlider("DISPLAY\\DEL001\\1".into()));
        let id_c = panel_hit_node_id(&PanelHit::BrightnessSlider("DISPLAY\\PHL002\\2".into()));
        assert_eq!(id_a, id_b);
        assert_ne!(id_a, id_c);
        assert_ne!(id_a, PANEL_ROOT_ID);
    }

    #[test]
    fn panel_tree_exposes_groups_sliders_switches_banner_alert_locked_and_language() {
        let mut monitors = MonitorInfo::mock_monitors();
        monitors[1].disabled = true;
        let settings = AppSettings::default();
        let strings = PanelStrings::default();
        let banner = PanelBanner {
            severity: BannerSeverity::Warning,
            message: "DDC/CI paused for unstable monitor".into(),
            show_retry: true,
            quarantined_monitor_ids: vec![],
        };
        let layout = PanelLayout::compute_for_indices_with_options(
            PANEL_WIDTH_DIP,
            &monitors,
            &[0, 1],
            &HashSet::new(),
            &settings,
            Some(&banner),
            1.0,
            None,
            0.0,
            false,
        );
        let focus = PanelHit::BrightnessSlider(monitors[0].id.clone());
        let ctx = PanelA11yContext {
            banner: Some(&banner),
            language_tag: "zh_Hans",
        };
        let (update, map) = build_panel_tree_update(
            &layout,
            &monitors,
            &settings,
            WorkerStatus::Connecting,
            &focus,
            &strings,
            &ctx,
            144.0,
        );
        assert_eq!(update.focus, panel_hit_node_id(&focus));
        assert_eq!(map.get(&update.focus), Some(&focus));
        assert_eq!(
            find_node(&update, PANEL_ROOT_ID).language(),
            Some("zh-Hans")
        );

        let alert = find_node(&update, PANEL_BANNER_ALERT_ID);
        assert_eq!(alert.role(), Role::Alert);
        assert_eq!(alert.live(), Some(Live::Assertive));
        assert_eq!(alert.label(), Some(banner.message.as_str()));

        let status = find_node(&update, PANEL_STATUS_ID);
        assert_eq!(status.role(), Role::Status);
        assert_eq!(status.live(), Some(Live::Polite));
        assert_eq!(status.label(), Some("Twinkle Tray · Connecting"));

        let slider0 = find_node(&update, panel_hit_node_id(&focus));
        assert_eq!(slider0.role(), Role::Slider);
        assert!(!slider0.is_disabled());
        assert_eq!(slider0.numeric_value(), Some(monitors[0].brightness as f64));
        let bounds = slider0.bounds().expect("slider bounds");
        assert!((bounds.x0 - layout.rows[0].brightness_slider.hit.left as f64 * 1.5).abs() < 0.01);

        let locked_slider = find_node(
            &update,
            panel_hit_node_id(&PanelHit::BrightnessSlider(monitors[1].id.clone())),
        );
        assert!(locked_slider.is_disabled());
    }

    #[test]
    fn settings_tree_exposes_tablist_selected_tab_live_status_combobox_listbox_and_spinbuttons() {
        let monitors = MonitorInfo::mock_monitors();
        let settings = AppSettings {
            scroll_amount: 7,
            overlay_timeout_ms: 2500,
            override_taskbar_position: Some("top".into()),
            ..Default::default()
        };
        let strings = PanelStrings::default();

        // General tab with language dropdown open & reset confirm pending
        let general_layout = SettingsLayout::compute_with_empty_reason(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::General,
            monitors.len(),
            None,
            0,
            0,
            &[],
            0.0,
            true,
            false,
            1.0,
            false,
            true,
        );
        let ctx = SettingsA11yContext {
            live_status_text: "Downloading v2.0... 42%",
            reset_confirm_pending: true,
            language_dropdown_open: true,
            language_tag: "fr",
            ..Default::default()
        };
        let (update, map) = build_settings_tree_update(
            &general_layout,
            &settings,
            &monitors,
            SettingsHit::ScrollPlus,
            &ctx,
            &strings,
            96.0,
        );
        assert_eq!(find_node(&update, SETTINGS_ROOT_ID).language(), Some("fr"));
        // Focusing ScrollPlus resolves to canonical ScrollMinus SpinButton ID.
        assert_eq!(update.focus, settings_hit_node_id(SettingsHit::ScrollMinus));
        assert_eq!(map.get(&update.focus), Some(&SettingsHit::ScrollMinus));

        let lang_combo = find_node(&update, settings_hit_node_id(SettingsHit::LanguageSelector));
        assert_eq!(lang_combo.role(), Role::ComboBox);
        assert_eq!(lang_combo.is_expanded(), Some(true));
        let listbox = find_node(&update, SETTINGS_LANGUAGE_LISTBOX_ID);
        assert_eq!(listbox.role(), Role::ListBox);
        assert!(!listbox.children().is_empty());

        let taskbar_btn = find_node(&update, settings_hit_node_id(SettingsHit::TaskbarPosCycle));
        assert_eq!(
            taskbar_btn.value(),
            Some(strings.taskbar_top_label.as_ref())
        );

        let scroll_spin = find_node(&update, settings_hit_node_id(SettingsHit::ScrollMinus));
        assert_eq!(scroll_spin.role(), Role::SpinButton);
        assert_eq!(scroll_spin.numeric_value(), Some(7.0));
        assert_eq!(scroll_spin.min_numeric_value(), Some(1.0));
        assert_eq!(scroll_spin.max_numeric_value(), Some(20.0));
        assert_eq!(scroll_spin.numeric_value_step(), Some(1.0));

        let timeout_spin = find_node(
            &update,
            settings_hit_node_id(SettingsHit::OverlayTimeoutMinus),
        );
        assert_eq!(timeout_spin.role(), Role::SpinButton);
        assert_eq!(timeout_spin.numeric_value(), Some(2500.0));

        let reset_alert = find_node(&update, SETTINGS_RESET_ALERT_ID);
        assert_eq!(reset_alert.role(), Role::Alert);
        assert_eq!(reset_alert.live(), Some(Live::Assertive));
        assert_eq!(
            reset_alert.label(),
            Some(strings.reset_confirm_prompt.as_ref())
        );

        let status = find_node(&update, SETTINGS_STATUS_ID);
        assert_eq!(status.live(), Some(Live::Polite));
        assert_eq!(status.label(), Some("Downloading v2.0... 42%"));
    }

    #[test]
    fn settings_tree_exposes_all_cycling_buttons_steppers_hotkeys_alerts_and_empty_monitors() {
        let monitors = MonitorInfo::mock_monitors();
        let mut settings = AppSettings::default();
        settings
            .user_vcp_overrides
            .insert(monitors[0].key.clone(), 0x13);
        settings.adjustment_times = vec![AdjustmentTimeRule {
            time: "18:30".into(),
            brightness: 45,
            enabled: true,
            sun_event: Some("sunset".into()),
            ..Default::default()
        }];
        settings.hotkeys = vec![HotkeyBinding {
            id: "hk_1".into(),
            name: "Dim".into(),
            accelerator: "Ctrl+Alt+F1".into(),
            action: "set_brightness".into(),
            brightness_value: 35,
            target_monitor: Some(monitors[0].key.clone()),
            enabled: true,
            ..Default::default()
        }];
        let strings = PanelStrings::default();

        // Monitors tab: VCP cycling + Min/Max spinbuttons
        let mon_layout = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::Monitors,
            monitors.len(),
            0,
            0,
            &[],
            0.0,
            false,
            false,
        );
        let (mon_u, _) = build_settings_tree_update(
            &mon_layout,
            &settings,
            &monitors,
            SettingsHit::None,
            &SettingsA11yContext::default(),
            &strings,
            96.0,
        );
        assert_eq!(
            find_node(
                &mon_u,
                settings_hit_node_id(SettingsHit::MonitorCycleVcp(0))
            )
            .value(),
            Some("0x13")
        );
        assert_eq!(
            find_node(
                &mon_u,
                settings_hit_node_id(SettingsHit::MonitorMinMinus(0))
            )
            .role(),
            Role::SpinButton
        );
        assert_eq!(
            find_node(
                &mon_u,
                settings_hit_node_id(SettingsHit::MonitorMaxMinus(0))
            )
            .role(),
            Role::SpinButton
        );

        // Time tab: solar trigger, speed, priority cycling + 4 spinbuttons
        let time_layout = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::TimeAdjustments,
            monitors.len(),
            settings.adjustment_times.len(),
            0,
            &[],
            0.0,
            false,
            false,
        );
        let (time_u, _) = build_settings_tree_update(
            &time_layout,
            &settings,
            &monitors,
            SettingsHit::None,
            &SettingsA11yContext::default(),
            &strings,
            96.0,
        );
        assert_eq!(
            find_node(
                &time_u,
                settings_hit_node_id(SettingsHit::TimeRuleCycleSun(0))
            )
            .value(),
            Some(strings.sun_sunset_label.as_ref())
        );
        assert!(
            find_node(&time_u, settings_hit_node_id(SettingsHit::TimeSpeedCycle))
                .value()
                .is_some()
        );
        assert!(find_node(
            &time_u,
            settings_hit_node_id(SettingsHit::TimePriorityCycle)
        )
        .value()
        .is_some());
        for hit in [
            SettingsHit::TimeRuleTimeMinus(0),
            SettingsHit::TimeRuleBrightMinus(0),
            SettingsHit::SunCalcLatMinus,
            SettingsHit::SunCalcLonMinus,
        ] {
            assert_eq!(
                find_node(&time_u, settings_hit_node_id(hit)).role(),
                Role::SpinButton
            );
        }

        // Hotkeys tab: badge value/description, conflict alert, action/target cycling, 2 spinbuttons
        let statuses = [HotkeyRegStatus::OsConflict];
        let hk_layout = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::Hotkeys,
            monitors.len(),
            0,
            settings.hotkeys.len(),
            &[true],
            0.0,
            false,
            false,
        );
        let hk_ctx = SettingsA11yContext {
            hotkey_statuses: &statuses,
            ..Default::default()
        };
        let (hk_u, _) = build_settings_tree_update(
            &hk_layout,
            &settings,
            &monitors,
            SettingsHit::None,
            &hk_ctx,
            &strings,
            96.0,
        );
        let badge = find_node(&hk_u, settings_hit_node_id(SettingsHit::HotkeyBadge(0)));
        assert_eq!(badge.value(), Some("Ctrl+Alt+F1"));
        assert!(badge.description().is_some());
        let conflict_alert = find_node(&hk_u, settings_hotkey_conflict_alert_id(0));
        assert_eq!(conflict_alert.role(), Role::Alert);
        assert_eq!(conflict_alert.live(), Some(Live::Assertive));
        assert_eq!(
            find_node(
                &hk_u,
                settings_hit_node_id(SettingsHit::HotkeyCycleAction(0))
            )
            .value(),
            Some(strings.hotkey_action_set_label.as_ref())
        );
        assert_eq!(
            find_node(
                &hk_u,
                settings_hit_node_id(SettingsHit::HotkeyCycleTarget(0))
            )
            .value(),
            Some(monitors[0].name.as_str())
        );
        assert_eq!(
            find_node(
                &hk_u,
                settings_hit_node_id(SettingsHit::HotkeyPresetMinus(0))
            )
            .role(),
            Role::SpinButton
        );
        assert_eq!(
            find_node(&hk_u, settings_hit_node_id(SettingsHit::HotkeyStepMinus)).role(),
            Role::SpinButton
        );

        // Hotkeys capture mode alert
        let cap_ctx = SettingsA11yContext {
            capturing_hotkey: Some(0),
            hotkey_statuses: &statuses,
            ..Default::default()
        };
        let (cap_u, _) = build_settings_tree_update(
            &hk_layout,
            &settings,
            &monitors,
            SettingsHit::None,
            &cap_ctx,
            &strings,
            96.0,
        );
        let cap_alert = find_node(&cap_u, SETTINGS_HOTKEY_CAPTURE_ALERT_ID);
        assert_eq!(cap_alert.role(), Role::Alert);
        assert_eq!(cap_alert.live(), Some(Live::Assertive));
        assert!(cap_alert
            .label()
            .unwrap_or_default()
            .contains(strings.hotkey_press_keys_hint.as_ref()));

        // Light Sensor tab: 4 spinbuttons
        let sensor_layout = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::LightSensor,
            monitors.len(),
            0,
            0,
            &[],
            0.0,
            false,
            false,
        );
        let (sen_u, _) = build_settings_tree_update(
            &sensor_layout,
            &settings,
            &monitors,
            SettingsHit::None,
            &SettingsA11yContext::default(),
            &strings,
            96.0,
        );
        for hit in [
            SettingsHit::SensorMinLuxMinus,
            SettingsHit::SensorMaxLuxMinus,
            SettingsHit::SensorMinBrightMinus,
            SettingsHit::SensorMaxBrightMinus,
        ] {
            assert_eq!(
                find_node(&sen_u, settings_hit_node_id(hit)).role(),
                Role::SpinButton
            );
        }

        // Monitors empty state Group + Label
        let empty_mon_layout = SettingsLayout::compute_with_empty_reason(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::Monitors,
            0,
            Some(EmptyDisplayReason::NoCompatibleDisplays),
            0,
            0,
            &[],
            0.0,
            false,
            false,
            1.0,
            false,
            false,
        );
        let (empty_u, _) = build_settings_tree_update(
            &empty_mon_layout,
            &settings,
            &[],
            SettingsHit::None,
            &SettingsA11yContext::default(),
            &strings,
            96.0,
        );
        let empty_grp = find_node(&empty_u, SETTINGS_MONITORS_EMPTY_GROUP_ID);
        assert_eq!(empty_grp.role(), Role::Group);
        let empty_lbl = find_node(&empty_u, SETTINGS_MONITORS_EMPTY_LABEL_ID);
        assert_eq!(empty_lbl.role(), Role::Label);
        assert!(empty_lbl
            .label()
            .unwrap_or_default()
            .contains(strings.empty_ddc_osd_hint.as_ref()));

        // About tab disabled update button with live label
        let about_layout = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::About,
            0,
            0,
            0,
            &[],
            0.0,
            false,
            false,
        );
        let upd_ctx = SettingsA11yContext {
            update_button_label: "Checking...",
            update_action_enabled: false,
            ..Default::default()
        };
        let (about_u, _) = build_settings_tree_update(
            &about_layout,
            &settings,
            &[],
            SettingsHit::None,
            &upd_ctx,
            &strings,
            96.0,
        );
        let upd_btn = find_node(
            &about_u,
            settings_hit_node_id(SettingsHit::CheckOrApplyUpdate),
        );
        assert_eq!(upd_btn.label(), Some("Checking..."));
        assert!(upd_btn.is_disabled());
    }

    #[test]
    fn overlay_and_intro_trees_expose_language_and_localized_strings() {
        let monitors = MonitorInfo::mock_monitors();
        let settings = AppSettings::default();
        let strings = PanelStrings {
            overlay_title: std::borrow::Cow::Borrowed("Superposition de luminosite"),
            brightness_label: std::borrow::Cow::Borrowed("Luminosite"),
            ..Default::default()
        };
        let ov_ctx = OverlayA11yContext {
            strings: &strings,
            language_tag: "fr",
        };
        let update = build_overlay_tree_update(&monitors, &settings, &ov_ctx, 216.0, 80.0, 96.0);
        let root = find_node(&update, OVERLAY_ROOT_ID);
        assert_eq!(root.language(), Some("fr"));
        assert_eq!(root.label(), Some("Superposition de luminosite"));
        let status = find_node(&update, OVERLAY_STATUS_ID);
        assert_eq!(status.role(), Role::Status);
        assert_eq!(status.live(), Some(Live::Polite));
        assert!(status.label().unwrap_or_default().contains('%'));

        let (w, h) = crate::renderer::intro_dimensions(1.0);
        let layout = IntroLayout::compute(w, h, 1.0, false);
        let (intro_u, map) =
            build_intro_tree_update(&layout, &strings, IntroHit::Dismiss, "ja", 96.0);
        assert_eq!(find_node(&intro_u, INTRO_ROOT_ID).language(), Some("ja"));
        assert_eq!(map.get(&intro_u.focus), Some(&IntroHit::Dismiss));
    }

    #[test]
    fn panel_and_settings_expose_link_and_button_roles_for_empty_states_and_about() {
        let settings = AppSettings::default();
        let strings = PanelStrings::default();
        let mut incompatible = MonitorInfo::mock_monitors()[0].clone();
        incompatible.disabled = true;
        let monitors = vec![incompatible];

        let panel_layout = PanelLayout::compute_for_indices_with_options(
            PANEL_WIDTH_DIP,
            &monitors,
            &[0],
            &HashSet::new(),
            &settings,
            None,
            1.0,
            None,
            0.0,
            false,
        );
        let (panel_update, _) = build_panel_tree_update(
            &panel_layout,
            &monitors,
            &settings,
            WorkerStatus::Mock,
            &PanelHit::TroubleshootingLink,
            &strings,
            &PanelA11yContext::default(),
            96.0,
        );
        let panel_link = find_node(
            &panel_update,
            panel_hit_node_id(&PanelHit::TroubleshootingLink),
        );
        assert_eq!(panel_link.role(), Role::Link);

        let about_layout = SettingsLayout::compute_with_empty_reason(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::About,
            0,
            None,
            0,
            0,
            &[],
            0.0,
            false,
            false,
            1.0,
            false,
            false,
        );
        let (about_update, _) = build_settings_tree_update(
            &about_layout,
            &settings,
            &[],
            SettingsHit::AboutGitHubLink,
            &SettingsA11yContext::default(),
            &strings,
            96.0,
        );
        for (hit, role) in [
            (SettingsHit::AboutGitHubLink, Role::Link),
            (SettingsHit::AboutTroubleshootingLink, Role::Link),
            (SettingsHit::AboutShowIntro, Role::Button),
        ] {
            assert_eq!(
                find_node(&about_update, settings_hit_node_id(hit)).role(),
                role
            );
        }
    }

    #[test]
    fn settings_a11y_tree_exposes_wave2_scroll_middle_click_and_spatial_sort_controls() {
        let settings = AppSettings::default();
        let strings = PanelStrings::default();
        let monitors = MonitorInfo::mock_monitors();

        let general_layout = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::General,
            monitors.len(),
            0,
            0,
            &[],
            0.0,
            false,
            false,
        );
        let (general_update, _) = build_settings_tree_update(
            &general_layout,
            &settings,
            &monitors,
            SettingsHit::TaskbarScrollTrayOnly,
            &SettingsA11yContext::default(),
            &strings,
            96.0,
        );
        let tray_btn = find_node(
            &general_update,
            settings_hit_node_id(SettingsHit::TaskbarScrollTrayOnly),
        );
        assert_eq!(tray_btn.role(), Role::Button);
        assert_eq!(tray_btn.toggled(), Some(Toggled::True));

        let invert_sw = find_node(
            &general_update,
            settings_hit_node_id(SettingsHit::ToggleInvertScroll),
        );
        assert_eq!(invert_sw.role(), Role::Switch);
        assert_eq!(invert_sw.toggled(), Some(Toggled::False));

        let middle_btn = find_node(
            &general_update,
            settings_hit_node_id(SettingsHit::TrayMiddleClickCycle),
        );
        assert_eq!(middle_btn.role(), Role::Button);

        let monitors_layout = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::Monitors,
            monitors.len(),
            0,
            0,
            &[],
            0.0,
            false,
            false,
        );
        let (monitors_update, _) = build_settings_tree_update(
            &monitors_layout,
            &settings,
            &monitors,
            SettingsHit::ToggleSortByWindowsLayout,
            &SettingsA11yContext::default(),
            &strings,
            96.0,
        );
        let sort_sw = find_node(
            &monitors_update,
            settings_hit_node_id(SettingsHit::ToggleSortByWindowsLayout),
        );
        assert_eq!(sort_sw.role(), Role::Switch);
        assert_eq!(sort_sw.toggled(), Some(Toggled::True));
        assert_eq!(
            find_node(
                &monitors_update,
                settings_hit_node_id(SettingsHit::MonitorMoveUp(0)),
            )
            .role(),
            Role::Button
        );
        assert_eq!(
            find_node(
                &monitors_update,
                settings_hit_node_id(SettingsHit::MonitorMoveDown(0)),
            )
            .role(),
            Role::Button
        );
    }

    #[test]
    fn settings_monitors_quarantine_recovery_button_exposes_button_role_and_display_name() {
        let mut monitors = MonitorInfo::mock_monitors();
        monitors[0].ddc_quarantined = true;
        monitors[1].ddc_quarantined = false;
        let settings = AppSettings::default();
        let strings = PanelStrings::default();
        let quarantined_flags: Vec<bool> = monitors.iter().map(|m| m.ddc_quarantined).collect();

        let layout = SettingsLayout::compute_with_monitor_flags(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::Monitors,
            monitors.len(),
            None,
            &quarantined_flags,
            0,
            &[],
            0,
            &[],
            0.0,
            0.0,
            false,
            false,
            1.0,
            false,
            false,
        );
        assert!(layout.monitor_cards[0].clear_quarantine_btn.is_some());
        assert!(layout.monitor_cards[1].clear_quarantine_btn.is_none());

        let (update, _) = build_settings_tree_update(
            &layout,
            &settings,
            &monitors,
            SettingsHit::MonitorClearQuarantine(0),
            &SettingsA11yContext::default(),
            &strings,
            96.0,
        );
        let btn = find_node(
            &update,
            settings_hit_node_id(SettingsHit::MonitorClearQuarantine(0)),
        );
        assert_eq!(btn.role(), Role::Button);
        let label = btn.label().unwrap_or("");
        assert!(
            label.contains(&monitors[0].name),
            "expected monitor name in a11y label, got: {label:?}"
        );
        assert!(
            label.contains(strings.reenable_ddc_label.as_ref()),
            "expected Re-enable DDC/CI label, got: {label:?}"
        );
    }

    #[test]
    fn missing_focused_hit_falls_back_to_window_root() {
        let monitors = MonitorInfo::mock_monitors();
        let settings = AppSettings::default();
        let strings = PanelStrings::default();

        let panel_layout = PanelLayout::compute_for_indices_with_options(
            PANEL_WIDTH_DIP,
            &monitors,
            &[0],
            &HashSet::new(),
            &settings,
            None,
            1.0,
            None,
            0.0,
            false,
        );
        let missing_panel_focus = PanelHit::BrightnessSlider("NONEXISTENT_MON".into());
        let (panel_update, _) = build_panel_tree_update(
            &panel_layout,
            &monitors,
            &settings,
            WorkerStatus::Live,
            &missing_panel_focus,
            &strings,
            &PanelA11yContext::default(),
            96.0,
        );
        assert_eq!(panel_update.focus, PANEL_ROOT_ID);

        let settings_layout = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::General,
            monitors.len(),
            0,
            0,
            &[],
            0.0,
            false,
            false,
        );
        let (settings_update, _) = build_settings_tree_update(
            &settings_layout,
            &settings,
            &monitors,
            SettingsHit::MonitorMoveUp(99),
            &SettingsA11yContext::default(),
            &strings,
            96.0,
        );
        assert_eq!(settings_update.focus, SETTINGS_ROOT_ID);

        let intro_layout = IntroLayout::compute(420.0, 360.0, 1.0, false);
        let (intro_update, _) =
            build_intro_tree_update(&intro_layout, &strings, IntroHit::None, "en", 96.0);
        assert_eq!(intro_update.focus, INTRO_ROOT_ID);
    }

    #[test]
    fn panel_tree_exposes_all_four_sliders_with_range_step_and_actions() {
        let mut monitors = MonitorInfo::mock_monitors();
        monitors[0].supports_contrast = true;
        monitors[0].contrast = 65;
        monitors[0].supports_volume = true;
        monitors[0].volume = 40;
        monitors[0].is_hdr = true;
        monitors[0].sdr_white_level_nits = Some(280.0);

        let settings = AppSettings {
            enable_contrast: true,
            enable_volume: true,
            ..Default::default()
        };

        let mut expanded = HashSet::new();
        expanded.insert(monitors[0].id.clone());

        let layout = PanelLayout::compute_for_indices_with_options(
            PANEL_WIDTH_DIP,
            &monitors,
            &[0],
            &expanded,
            &settings,
            None,
            1.0,
            None,
            0.0,
            false,
        );
        let strings = PanelStrings::default();
        let (update, map) = build_panel_tree_update(
            &layout,
            &monitors,
            &settings,
            WorkerStatus::Live,
            &PanelHit::None,
            &strings,
            &PanelA11yContext::default(),
            96.0,
        );

        let mon_id = monitors[0].id.clone();
        let slider_hits = [
            PanelHit::BrightnessSlider(mon_id.clone()),
            PanelHit::ContrastSlider(mon_id.clone()),
            PanelHit::VolumeSlider(mon_id.clone()),
            PanelHit::SdrSlider(mon_id),
        ];
        for hit in slider_hits {
            let id = panel_hit_node_id(&hit);
            assert_eq!(map.get(&id), Some(&hit));
            let node = find_node(&update, id);
            assert_eq!(node.role(), Role::Slider);
            assert_eq!(node.min_numeric_value(), Some(0.0));
            assert_eq!(node.max_numeric_value(), Some(100.0));
            assert_eq!(node.numeric_value_step(), Some(1.0));
            assert!(node.supports_action(Action::Focus));
            assert!(node.supports_action(Action::SetValue));
            assert!(node.supports_action(Action::Increment));
            assert!(node.supports_action(Action::Decrement));
        }
    }

    #[test]
    fn time_rule_disclosure_and_edit_buttons_expose_expanded_and_value_in_uia() {
        let monitors = MonitorInfo::mock_monitors();
        let settings = AppSettings {
            suncalc_lat: 37.77,
            suncalc_lon: -122.42,
            adjustment_times: vec![AdjustmentTimeRule {
                time: "18:30".into(),
                brightness: 45,
                enabled: true,
                ..Default::default()
            }],
            hotkeys: vec![HotkeyBinding {
                id: "hk_vcp".into(),
                name: "VCP".into(),
                accelerator: "Ctrl+Alt+V".into(),
                action: "set_vcp".into(),
                vcp_code: Some(0x10),
                vcp_value: Some(75),
                enabled: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let strings = PanelStrings::default();

        // Collapsed time rule disclosure
        let collapsed_set: HashSet<usize> = HashSet::new();
        let time_layout = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::TimeAdjustments,
            monitors.len(),
            settings.adjustment_times.len(),
            0,
            &[false],
            0.0,
            false,
            false,
        );
        let ctx_collapsed = SettingsA11yContext {
            expanded_time_rules: Some(&collapsed_set),
            ..Default::default()
        };
        let (u_collapsed, _) = build_settings_tree_update(
            &time_layout,
            &settings,
            &monitors,
            SettingsHit::None,
            &ctx_collapsed,
            &strings,
            96.0,
        );
        assert_eq!(
            find_node(
                &u_collapsed,
                settings_hit_node_id(SettingsHit::TimeRuleMonitorsToggle(0))
            )
            .is_expanded(),
            Some(false)
        );
        assert_eq!(
            find_node(
                &u_collapsed,
                settings_hit_node_id(SettingsHit::TimeRuleEditTime(0))
            )
            .value(),
            Some("18:30")
        );
        let coords_val = find_node(
            &u_collapsed,
            settings_hit_node_id(SettingsHit::SunCalcEditCoords),
        )
        .value()
        .expect("SunCalcEditCoords value");
        assert!(coords_val.contains("37.77") && coords_val.contains("-122.42"));

        // Expanded time rule disclosure
        let expanded_set: HashSet<usize> = [0].into_iter().collect();
        let time_layout_exp = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::TimeAdjustments,
            monitors.len(),
            settings.adjustment_times.len(),
            0,
            &[true],
            0.0,
            false,
            false,
        );
        let ctx_expanded = SettingsA11yContext {
            expanded_time_rules: Some(&expanded_set),
            ..Default::default()
        };
        let (u_expanded, _) = build_settings_tree_update(
            &time_layout_exp,
            &settings,
            &monitors,
            SettingsHit::None,
            &ctx_expanded,
            &strings,
            96.0,
        );
        assert_eq!(
            find_node(
                &u_expanded,
                settings_hit_node_id(SettingsHit::TimeRuleMonitorsToggle(0))
            )
            .is_expanded(),
            Some(true)
        );

        // HotkeyEditVcp value
        let hk_layout = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::Hotkeys,
            monitors.len(),
            0,
            settings.hotkeys.len(),
            &[],
            0.0,
            false,
            false,
        );
        let (hk_u, _) = build_settings_tree_update(
            &hk_layout,
            &settings,
            &monitors,
            SettingsHit::None,
            &SettingsA11yContext::default(),
            &strings,
            96.0,
        );
        let vcp_val = find_node(&hk_u, settings_hit_node_id(SettingsHit::HotkeyEditVcp(0)))
            .value()
            .expect("HotkeyEditVcp value");
        assert!(vcp_val.contains("0x10") && vcp_val.contains("75"));
    }

    #[test]
    fn light_sensor_uia_exposes_polite_status_and_assertive_alerts_for_all_sensor_errors() {
        let monitors = MonitorInfo::mock_monitors();
        let settings = AppSettings::default();
        let strings = PanelStrings::default();
        let layout = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::LightSensor,
            monitors.len(),
            0,
            0,
            &[],
            0.0,
            false,
            false,
        );

        // Live lux reading: polite status present, no alert.
        let ctx_live = SettingsA11yContext {
            current_lux: Some(245.6),
            current_sensor_error: None,
            ..Default::default()
        };
        let (u_live, _) = build_settings_tree_update(
            &layout,
            &settings,
            &monitors,
            SettingsHit::None,
            &ctx_live,
            &strings,
            96.0,
        );
        let status_live = find_node(&u_live, SETTINGS_SENSOR_STATUS_ID);
        assert_eq!(status_live.role(), Role::Status);
        assert_eq!(status_live.live(), Some(Live::Polite));
        assert!(status_live
            .label()
            .unwrap_or_default()
            .contains("245.6 lux"));
        assert!(
            !u_live
                .nodes
                .iter()
                .any(|(id, _)| *id == SETTINGS_SENSOR_ALERT_ID),
            "no sensor alert when reading is healthy"
        );

        // Unavailable (None / None): polite status present, no alert.
        let (u_none, _) = build_settings_tree_update(
            &layout,
            &settings,
            &monitors,
            SettingsHit::None,
            &SettingsA11yContext::default(),
            &strings,
            96.0,
        );
        let status_none = find_node(&u_none, SETTINGS_SENSOR_STATUS_ID);
        assert_eq!(status_none.role(), Role::Status);
        assert_eq!(status_none.live(), Some(Live::Polite));
        assert!(!u_none
            .nodes
            .iter()
            .any(|(id, _)| *id == SETTINGS_SENSOR_ALERT_ID));

        // All 5 SensorError variants emit assertive Role::Alert.
        let all_errors = [
            SensorError::Unavailable,
            SensorError::PermissionDenied,
            SensorError::Disconnected,
            SensorError::ReadFailed("COM error".into()),
            SensorError::InvalidReading(f64::NAN),
        ];
        for err in &all_errors {
            let ctx_err = SettingsA11yContext {
                current_lux: None,
                current_sensor_error: Some(err),
                ..Default::default()
            };
            let (u_err, _) = build_settings_tree_update(
                &layout,
                &settings,
                &monitors,
                SettingsHit::None,
                &ctx_err,
                &strings,
                96.0,
            );
            let alert = find_node(&u_err, SETTINGS_SENSOR_ALERT_ID);
            assert_eq!(alert.role(), Role::Alert);
            assert_eq!(alert.live(), Some(Live::Assertive));
            assert_eq!(alert.label(), Some(format_sensor_error(err, &strings)));
        }
    }

    #[test]
    fn wave3_settings_controls_are_exposed_in_uia_and_focus_order() {
        let monitors = MonitorInfo::mock_monitors();
        let settings = AppSettings::default();
        let strings = PanelStrings::default();
        let ctx = SettingsA11yContext::default();

        // General tab: startup restore, auto-apply, skip monitor, AC/Battery profiles.
        let gen_layout = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::General,
            monitors.len(),
            0,
            0,
            &[],
            0.0,
            false,
            false,
        );
        let (gen_u, gen_map) = build_settings_tree_update(
            &gen_layout,
            &settings,
            &monitors,
            SettingsHit::None,
            &ctx,
            &strings,
            96.0,
        );
        for hit in [
            SettingsHit::ToggleApplyBrightnessAtStartup,
            SettingsHit::ToggleAutoApplyBrightness,
            SettingsHit::ToggleSkipAutoApplyMonitor(0),
            SettingsHit::ToggleAcBrightnessProfile,
            SettingsHit::AcBrightnessMinus,
            SettingsHit::ToggleBatteryBrightnessProfile,
            SettingsHit::BatteryBrightnessMinus,
        ] {
            let id = settings_hit_node_id(hit);
            assert!(
                gen_map.contains_key(&id),
                "missing General a11y node {hit:?}"
            );
            let _ = find_node(&gen_u, id);
        }

        // Monitors tab: extended-minimum breakpoint and calibration controls.
        let mon_layout = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::Monitors,
            monitors.len(),
            0,
            0,
            &[],
            0.0,
            false,
            false,
        );
        let (mon_u, mon_map) = build_settings_tree_update(
            &mon_layout,
            &settings,
            &monitors,
            SettingsHit::None,
            &ctx,
            &strings,
            96.0,
        );
        for hit in [
            SettingsHit::MonitorExtMinBpMinus(0),
            SettingsHit::MonitorCalAdd(0),
            SettingsHit::MonitorCalInputMinus(0),
            SettingsHit::MonitorCalOutputMinus(0),
            SettingsHit::MonitorCalRemove(0),
            SettingsHit::MonitorCalReset(0),
        ] {
            let id = settings_hit_node_id(hit);
            assert!(
                mon_map.contains_key(&id),
                "missing Monitor a11y node {hit:?}"
            );
            let _ = find_node(&mon_u, id);
        }

        // Features tab: Check Current Values toggle.
        let feat_layout = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::Features,
            monitors.len(),
            0,
            0,
            &[],
            0.0,
            false,
            false,
        );
        let (feat_u, feat_map) = build_settings_tree_update(
            &feat_layout,
            &settings,
            &monitors,
            SettingsHit::None,
            &ctx,
            &strings,
            96.0,
        );
        let check_id = settings_hit_node_id(SettingsHit::ToggleCheckCurrentValues);
        assert!(feat_map.contains_key(&check_id));
        assert_eq!(find_node(&feat_u, check_id).role(), Role::Switch);
    }
}
