use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use tt_automation::light_sensor::SensorError;
use tt_core::{
    percent_to_sdr_nits, resolve_remap, uses_gamma_slider, AppSettings, AutomationPriority,
    BackdropMode, HotkeyBinding, MonitorInfo, MonitorType, OverlayStyle, ScheduleTransitionSpeed,
    ThemeMode,
};
use windows::core::{w, PCWSTR};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BEZIER_SEGMENT, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW,
    D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1PathGeometry, ID2D1RenderTarget, ID2D1SolidColorBrush,
    ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_CAP_STYLE_ROUND, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_LINE_JOIN_ROUND, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_LIGHT,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_REGULAR,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_READING_DIRECTION_RIGHT_TO_LEFT, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_WORD_WRAPPING,
    DWRITE_WORD_WRAPPING_EMERGENCY_BREAK, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};

use crate::ipc::WorkerStatus;
use crate::memory::MemoryStats;
use crate::theme::{best_on_accent_fg, with_alpha, Palette};

pub const PANEL_WIDTH_DIP: f32 = 356.0;
pub const OVERLAY_WIDTH_DIP: f32 = 216.0;
pub const SETTINGS_WIDTH_DIP: f32 = 720.0;
pub const SETTINGS_HEIGHT_DIP: f32 = 500.0;
pub const INTRO_WIDTH_DIP: f32 = 460.0;
pub const INTRO_HEIGHT_DIP: f32 = 396.0;
pub const MIN_SETTINGS_WIDTH_DIP: f32 = 560.0;
pub const MIN_SETTINGS_HEIGHT_DIP: f32 = 400.0;
pub const SETTINGS_SIDEBAR_WIDTH_DIP: f32 = 188.0;
pub const MIN_TARGET_SIZE_DIP: f32 = 24.0;
pub const TOGGLE_WIDTH_DIP: f32 = 44.0;
pub const TOGGLE_HEIGHT_DIP: f32 = 24.0;

pub const GITHUB_REPO_URL: &str = "https://github.com/ID-VerNe/twinkle-tray-rs";
pub const TROUBLESHOOTING_GUIDE_URL: &str =
    "https://github.com/ID-VerNe/twinkle-tray-rs#ddcci-troubleshooting";

/// Computes the First-Run Intro window DIP dimensions scaled proportionally for `TextScaleFactor`.
pub fn intro_dimensions(text_scale: f32) -> (f32, f32) {
    let ts = text_scale.clamp(1.0, 2.25);
    let w = (INTRO_WIDTH_DIP * (1.0 + (ts - 1.0) * 0.55))
        .round()
        .min(760.0);
    let h = (INTRO_HEIGHT_DIP * (1.0 + (ts - 1.0) * 0.85))
        .round()
        .min(740.0);
    (w, h)
}

/// Reason why no controllable monitor rows are shown in the Brightness Panel or Monitors tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyDisplayReason {
    /// Windows reported zero physical displays.
    NoDisplays,
    /// Displays are connected, but none support DDC/CI, WMI, HDR SDR, or Gamma control.
    NoCompatibleDisplays,
    /// Controllable displays exist, but all are currently hidden by user settings or closed lid.
    AllDisplaysHidden,
}

/// Classifies whether the Brightness Panel should show an empty state and why.
pub fn classify_panel_empty_state(
    all_monitors: &[MonitorInfo],
    visible_indices: &[usize],
    settings: &AppSettings,
) -> Option<EmptyDisplayReason> {
    if all_monitors.is_empty() {
        return Some(EmptyDisplayReason::NoDisplays);
    }
    if all_monitors.iter().all(|m| is_monitor_locked(m, settings)) {
        return Some(EmptyDisplayReason::NoCompatibleDisplays);
    }
    if visible_indices.is_empty() {
        return Some(EmptyDisplayReason::AllDisplaysHidden);
    }
    None
}

/// Classifies whether the Settings → Monitors tab should display an empty or DDC/CI guidance card.
pub fn classify_monitors_tab_empty_state(
    all_monitors: &[MonitorInfo],
    settings: &AppSettings,
) -> Option<EmptyDisplayReason> {
    if all_monitors.is_empty() {
        return Some(EmptyDisplayReason::NoDisplays);
    }
    if all_monitors.iter().all(|m| is_monitor_locked(m, settings)) {
        return Some(EmptyDisplayReason::NoCompatibleDisplays);
    }
    None
}

/// Normalizes a locale identifier (e.g. `"zh_Hans"`) to a BCP-47 hyphen tag (`"zh-Hans"`).
pub fn normalize_bcp47_locale(code: &str) -> String {
    let trimmed = code.trim();
    if trimmed.is_empty() {
        return "en-US".to_string();
    }
    trimmed.replace('_', "-")
}

/// Mirrors an x-coordinate horizontally inside `[0, container_width]` when `is_rtl` is true.
#[inline]
pub fn mirror_x(x: f32, container_width: f32, is_rtl: bool) -> f32 {
    if is_rtl {
        container_width - x
    } else {
        x
    }
}

/// Mirrors a rectangle horizontally inside `[0, container_width]` when `is_rtl` is true.
#[inline]
pub fn mirror_rect(r: D2D_RECT_F, container_width: f32, is_rtl: bool) -> D2D_RECT_F {
    if is_rtl {
        D2D_RECT_F {
            left: container_width - r.right,
            top: r.top,
            right: container_width - r.left,
            bottom: r.bottom,
        }
    } else {
        r
    }
}

/// Mirrors a point horizontally inside `[0, container_width]` when `is_rtl` is true.
#[inline]
pub fn mirror_point(p: D2D_POINT_2F, container_width: f32, is_rtl: bool) -> D2D_POINT_2F {
    D2D_POINT_2F {
        x: mirror_x(p.x, container_width, is_rtl),
        y: p.y,
    }
}

/// Wrapping horizontal flow-row layout helper enforcing >= `MIN_TARGET_SIZE_DIP` targets.
#[derive(Debug, Clone)]
pub struct FlowRow {
    left: f32,
    right: f32,
    x: f32,
    y: f32,
    row_h: f32,
    h_gap: f32,
    v_gap: f32,
}

impl FlowRow {
    pub fn new(left: f32, right: f32, top: f32, h_gap: f32, v_gap: f32) -> Self {
        Self {
            left,
            right: right.max(left + MIN_TARGET_SIZE_DIP),
            x: left,
            y: top,
            row_h: 0.0,
            h_gap,
            v_gap,
        }
    }

    /// Places a single interactive item of `(w, h)` (clamped to `>= MIN_TARGET_SIZE_DIP`),
    /// wrapping to a new row if it would exceed `self.right`.
    pub fn place(&mut self, w: f32, h: f32) -> D2D_RECT_F {
        let avail_w = (self.right - self.left).max(MIN_TARGET_SIZE_DIP);
        let item_w = w.max(MIN_TARGET_SIZE_DIP).min(avail_w);
        let item_h = h.max(MIN_TARGET_SIZE_DIP);
        if self.x > self.left && self.x + item_w > self.right + 0.5 {
            self.x = self.left;
            self.y += self.row_h + self.v_gap;
            self.row_h = 0.0;
        }
        let r = rect(self.x, self.y, self.x + item_w, self.y + item_h);
        self.x = r.right + self.h_gap;
        self.row_h = self.row_h.max(item_h);
        r
    }

    /// Places a contiguous group of items (e.g. label + minus + value + plus) on one line,
    /// wrapping the whole group to the next line if it would exceed `self.right`.
    pub fn place_group(&mut self, widths: &[f32], spec: FlowGroupSpec) -> Vec<D2D_RECT_F> {
        let item_h = spec.height.max(MIN_TARGET_SIZE_DIP);
        let inner_gap = spec.inner_gap.max(0.0);
        let total_w: f32 =
            widths.iter().sum::<f32>() + inner_gap * widths.len().saturating_sub(1) as f32;
        if self.x > self.left && self.x + total_w > self.right + 0.5 {
            self.x = self.left;
            self.y += self.row_h + self.v_gap;
            self.row_h = 0.0;
        }
        let mut out = Vec::with_capacity(widths.len());
        let mut gx = self.x;
        let max_r = self.right;
        for (idx, &w) in widths.iter().enumerate() {
            let right_x = (gx + w).min(max_r).max(gx + 1.0);
            let r = rect(gx, self.y, right_x, self.y + item_h);
            out.push(r);
            gx = r.right
                + if idx + 1 < widths.len() {
                    inner_gap
                } else {
                    0.0
                };
        }
        self.x = gx + self.h_gap;
        self.row_h = self.row_h.max(item_h);
        out
    }

    /// Bottom y-coordinate of the last placed item (or initial `top` if nothing placed).
    pub fn bottom(&self) -> f32 {
        self.y + self.row_h
    }
}

/// Typed sizing specification for [`FlowRow::place_group`] so horizontal gap and
/// control height cannot be accidentally swapped at call sites.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlowGroupSpec {
    pub inner_gap: f32,
    pub height: f32,
}

/// Computes a text-scale-aware interactive control height in DIPs that preserves
/// the exact `MIN_TARGET_SIZE_DIP` (24 DIP) baseline at 100% text scale while
/// growing proportionally with Windows `TextScaleFactor` so button text never clips.
pub fn scaled_control_height(text_scale: f32) -> f32 {
    let ts = text_scale.clamp(1.0, 2.25);
    if (ts - 1.0).abs() < 0.001 {
        MIN_TARGET_SIZE_DIP
    } else {
        (12.0 * ts * 1.35 + 8.0).ceil().max(MIN_TARGET_SIZE_DIP)
    }
}

#[inline]
fn union_rects_pair(a: D2D_RECT_F, b: D2D_RECT_F) -> D2D_RECT_F {
    rect(
        a.left.min(b.left),
        a.top.min(b.top),
        a.right.max(b.right),
        a.bottom.max(b.bottom),
    )
}

#[inline]
fn union_rects_triple(a: D2D_RECT_F, b: D2D_RECT_F, c: D2D_RECT_F) -> D2D_RECT_F {
    union_rects_pair(union_rects_pair(a, b), c)
}

/// Formats a localized error string for any [`SensorError`] variant.
/// Shared between Direct2D painting and AccessKit UIA tree construction.
pub fn format_sensor_error<'a>(err: &SensorError, s: &'a PanelStrings) -> &'a str {
    match err {
        SensorError::Unavailable => s.sensor_err_unavailable.as_ref(),
        SensorError::PermissionDenied => s.sensor_err_permission_denied.as_ref(),
        SensorError::Disconnected => s.sensor_err_disconnected.as_ref(),
        SensorError::InvalidReading(_) => s.sensor_err_invalid_reading.as_ref(),
        SensorError::ReadFailed(_) => s.sensor_err_read_failed.as_ref(),
    }
}

/// Formats the Light Sensor reading line (`"Current reading: ..."`).
/// Shared between Direct2D painting and AccessKit UIA tree construction.
pub fn format_sensor_reading_line(
    current_lux: Option<f64>,
    current_sensor_error: Option<&SensorError>,
    s: &PanelStrings,
) -> String {
    let lux_str = if let Some(l) = current_lux {
        format!("{l:.1} lux")
    } else if let Some(err) = current_sensor_error {
        format_sensor_error(err, s).to_string()
    } else {
        s.unavailable_label.to_string()
    };
    format!("{}: {lux_str}", s.current_reading_label)
}

/// Formats the Light Sensor polling and mapping range summary caption.
/// Shared between Direct2D painting and AccessKit UIA tree construction.
pub fn format_sensor_polling_summary(cfg: &tt_core::LightSensorConfig, s: &PanelStrings) -> String {
    format!(
        "{}: {} ms   ·   {:.0}–{:.0} lux   ·   {}–{}%",
        s.sensor_poll_label,
        cfg.polling_ms,
        cfg.min_lux,
        cfg.max_lux,
        cfg.min_brightness,
        cfg.max_brightness
    )
}

/// Shared overlay window dimensions `(width_dip, height_dip)` for live windows and PNG previews.
///
/// Preserves exact baseline geometry at `text_scale == 1.0` while scaling value boxes,
/// rows, and columns proportionally for Windows text scale factors up to `2.25`.
pub fn overlay_dimensions(monitor_count: usize, classic: bool, text_scale: f32) -> (f32, f32) {
    let ts = text_scale.clamp(1.0, 2.25);
    if classic {
        let col_w = (40.0 * ts).ceil();
        let val_h = (20.0 * ts).ceil();
        let height = 138.0 + (val_h - 20.0);
        ((26.0 + col_w * monitor_count as f32).max(110.0), height)
    } else {
        let val_w = (30.0 * ts).ceil();
        let row_h = (28.0 * ts).ceil();
        let width = OVERLAY_WIDTH_DIP + (val_w - 30.0);
        (width, 24.0 + monitor_count as f32 * row_h)
    }
}

/// Pure geometry for a single vertical monitor column in the Classic OSD overlay.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClassicOverlayColumn {
    pub center_x: f32,
    pub icon_center: D2D_POINT_2F,
    pub track_rect: D2D_RECT_F,
    pub value_rect: D2D_RECT_F,
}

impl ClassicOverlayColumn {
    /// Computes the bottom-to-top filled rectangle for `brightness` (clamped to `0..=100`).
    pub fn fill_rect(&self, brightness: u8) -> D2D_RECT_F {
        let t = (brightness as f32 / 100.0).clamp(0.0, 1.0);
        let track_h = (self.track_rect.bottom - self.track_rect.top).max(0.0);
        let fill_top = self.track_rect.bottom - track_h * t;
        rect(
            self.track_rect.left,
            fill_top,
            self.track_rect.right,
            self.track_rect.bottom,
        )
    }
}

/// Computes horizontally centered Classic OSD vertical columns inside `(width, height)`.
/// When `is_rtl` is true, columns are mirrored right-to-left.
pub fn compute_classic_overlay_columns(
    monitor_count: usize,
    width: f32,
    height: f32,
    text_scale: f32,
    is_rtl: bool,
) -> Vec<ClassicOverlayColumn> {
    if monitor_count == 0 {
        return Vec::new();
    }
    let ts = text_scale.clamp(1.0, 2.25);
    let col_w = (40.0 * ts).ceil();
    let val_h = (20.0 * ts).ceil();
    let group_w = monitor_count as f32 * col_w;
    let start_x = (width - group_w) * 0.5;
    let icon_y = 22.0;
    let track_top = 36.0;
    let val_bottom = height - 8.0;
    let val_top = val_bottom - val_h;
    let track_bottom = (val_top - 6.0).max(track_top + 4.0);
    let track_half_w = 2.0;

    let mut cols = Vec::with_capacity(monitor_count);
    for i in 0..monitor_count {
        let ltr_center_x = start_x + (i as f32 + 0.5) * col_w;
        let center_x = mirror_x(ltr_center_x, width, is_rtl);
        cols.push(ClassicOverlayColumn {
            center_x,
            icon_center: D2D_POINT_2F {
                x: center_x,
                y: icon_y,
            },
            track_rect: mirror_rect(
                rect(
                    ltr_center_x - track_half_w,
                    track_top,
                    ltr_center_x + track_half_w,
                    track_bottom,
                ),
                width,
                is_rtl,
            ),
            value_rect: mirror_rect(
                rect(
                    ltr_center_x - col_w * 0.5,
                    val_top,
                    ltr_center_x + col_w * 0.5,
                    val_bottom,
                ),
                width,
                is_rtl,
            ),
        });
    }
    cols
}

pub const FOOTER_HEIGHT_DIP: f32 = 52.0;
const PANEL_PAD_X: f32 = 20.0;
const PANEL_PAD_TOP: f32 = 18.0;
const PANEL_PAD_BOTTOM: f32 = 12.0;
const MONITOR_ROW_HEIGHT: f32 = 70.0;
const MONITOR_ROW_HEIGHT_COMPACT: f32 = 56.0;
const MONITOR_FEATURE_ROW_HEIGHT: f32 = 34.0;
const INPUT_PILL_HEIGHT: f32 = 24.0;
const INPUT_PILL_GAP: f32 = 5.0;
const INPUT_SECTION_PAD_Y: f32 = 6.0;
const MONITOR_GAP: f32 = 12.0;
const MONITOR_GAP_COMPACT: f32 = 8.0;
const PANEL_RADIUS: f32 = 8.0;

/// Localized UI strings passed from `tt-i18n` (zero-allocation English fallback via `Default`).
#[derive(Debug, Clone)]
pub struct PanelStrings {
    pub title: Cow<'static, str>,
    pub no_monitors: Cow<'static, str>,
    pub retry: Cow<'static, str>,
    pub mock_suffix: Cow<'static, str>,
    pub connecting_suffix: Cow<'static, str>,
    pub offline_suffix: Cow<'static, str>,
    pub contrast_label: Cow<'static, str>,
    pub volume_label: Cow<'static, str>,
    pub sdr_label: Cow<'static, str>,
    pub inputs_label: Cow<'static, str>,
    pub sleep_tooltip: Cow<'static, str>,
    pub link_tooltip: Cow<'static, str>,
    pub refresh_tooltip: Cow<'static, str>,
    pub settings_tooltip: Cow<'static, str>,
    pub nav_general: Cow<'static, str>,
    pub nav_monitors: Cow<'static, str>,
    pub nav_features: Cow<'static, str>,
    pub nav_time: Cow<'static, str>,
    pub nav_hotkeys: Cow<'static, str>,
    pub nav_sensor: Cow<'static, str>,
    pub nav_about: Cow<'static, str>,
    // Common & Settings labels
    pub close_label: Cow<'static, str>,
    pub brightness_label: Cow<'static, str>,
    pub min_label: Cow<'static, str>,
    pub max_label: Cow<'static, str>,
    pub raw_label: Cow<'static, str>,
    pub hide_label: Cow<'static, str>,
    pub hidden_label: Cow<'static, str>,
    pub ddc_on_label: Cow<'static, str>,
    pub ddc_off_label: Cow<'static, str>,
    pub hdr_sdr_label: Cow<'static, str>,
    pub gamma_label: Cow<'static, str>,
    pub extend_min_label: Cow<'static, str>,
    pub add_rule_label: Cow<'static, str>,
    pub enable_sensor_label: Cow<'static, str>,
    pub sensor_source_label: Cow<'static, str>,
    pub sensor_windows_label: Cow<'static, str>,
    pub sensor_fake_label: Cow<'static, str>,
    pub min_lux_label: Cow<'static, str>,
    pub max_lux_label: Cow<'static, str>,
    pub min_bright_label: Cow<'static, str>,
    pub max_bright_label: Cow<'static, str>,
    pub no_rules_hint: Cow<'static, str>,
    pub about_subtitle: Cow<'static, str>,
    pub memory_title: Cow<'static, str>,
    pub current_reading_label: Cow<'static, str>,
    pub unavailable_label: Cow<'static, str>,
    pub storage_label: Cow<'static, str>,
    pub updates_title: Cow<'static, str>,
    pub check_updates_label: Cow<'static, str>,
    pub update_available_label: Cow<'static, str>,
    pub up_to_date_label: Cow<'static, str>,
    // Phase 5 parity labels
    pub sleep_action_label: Cow<'static, str>,
    pub sleep_windows_label: Cow<'static, str>,
    pub sleep_ddc_label: Cow<'static, str>,
    pub tray_style_label: Cow<'static, str>,
    pub tray_sun_label: Cow<'static, str>,
    pub tray_percent_label: Cow<'static, str>,
    pub open_settings_label: Cow<'static, str>,
    pub reset_settings_label: Cow<'static, str>,
    pub add_hotkey_label: Cow<'static, str>,
    pub vcp_auto_label: Cow<'static, str>,
    pub sun_fixed_label: Cow<'static, str>,
    // Phase 6 parity labels
    pub hotkey_step_label: Cow<'static, str>,
    pub hotkeys_break_linked_label: Cow<'static, str>,
    pub overlay_timeout_label: Cow<'static, str>,
    pub taskbar_pos_label: Cow<'static, str>,
    pub lat_label: Cow<'static, str>,
    pub lon_label: Cow<'static, str>,
    pub rename_label: Cow<'static, str>,
    // General tab
    pub theme_label: Cow<'static, str>,
    pub theme_system_label: Cow<'static, str>,
    pub theme_dark_label: Cow<'static, str>,
    pub theme_light_label: Cow<'static, str>,
    pub backdrop_label: Cow<'static, str>,
    pub backdrop_mica_label: Cow<'static, str>,
    pub backdrop_acrylic_label: Cow<'static, str>,
    pub backdrop_solid_label: Cow<'static, str>,
    pub overlay_style_label: Cow<'static, str>,
    pub overlay_win11_label: Cow<'static, str>,
    pub overlay_classic_label: Cow<'static, str>,
    pub disable_overlay_label: Cow<'static, str>,
    pub apply_brightness_startup_label: Cow<'static, str>,
    pub auto_apply_brightness_label: Cow<'static, str>,
    pub skip_auto_apply_label: Cow<'static, str>,
    pub ac_profile_label: Cow<'static, str>,
    pub ac_level_label: Cow<'static, str>,
    pub battery_profile_label: Cow<'static, str>,
    pub battery_level_label: Cow<'static, str>,
    pub extend_min_bp_label: Cow<'static, str>,
    pub calibration_label: Cow<'static, str>,
    pub cal_add_label: Cow<'static, str>,
    pub cal_in_label: Cow<'static, str>,
    pub cal_out_label: Cow<'static, str>,
    pub cal_reset_label: Cow<'static, str>,
    pub taskbar_auto_label: Cow<'static, str>,
    pub taskbar_bottom_label: Cow<'static, str>,
    pub taskbar_top_label: Cow<'static, str>,
    pub taskbar_left_label: Cow<'static, str>,
    pub taskbar_right_label: Cow<'static, str>,
    pub auto_launch_label: Cow<'static, str>,
    pub linked_brightness_label: Cow<'static, str>,
    pub show_percentage_label: Cow<'static, str>,
    pub compact_panel_label: Cow<'static, str>,
    pub hide_closed_lid_label: Cow<'static, str>,
    pub use_mock_label: Cow<'static, str>,
    pub scroll_step_label: Cow<'static, str>,
    pub taskbar_scroll_label: Cow<'static, str>,
    pub taskbar_scroll_off_label: Cow<'static, str>,
    pub taskbar_scroll_tray_label: Cow<'static, str>,
    pub taskbar_scroll_full_label: Cow<'static, str>,
    pub invert_scroll_label: Cow<'static, str>,
    pub tray_middle_click_label: Cow<'static, str>,
    pub tray_middle_none_label: Cow<'static, str>,
    pub tray_middle_toggle_label: Cow<'static, str>,
    pub tray_middle_sleep_label: Cow<'static, str>,
    pub tray_middle_refresh_label: Cow<'static, str>,
    pub sort_by_layout_label: Cow<'static, str>,
    // Features tab
    pub feat_contrast_title: Cow<'static, str>,
    pub feat_contrast_desc: Cow<'static, str>,
    pub feat_volume_title: Cow<'static, str>,
    pub feat_volume_desc: Cow<'static, str>,
    pub feat_input_title: Cow<'static, str>,
    pub feat_input_desc: Cow<'static, str>,
    pub feat_power_title: Cow<'static, str>,
    pub feat_power_desc: Cow<'static, str>,
    pub feat_check_current_title: Cow<'static, str>,
    pub feat_check_current_desc: Cow<'static, str>,
    // Time / SunCalc
    pub sun_sunrise_label: Cow<'static, str>,
    pub sun_sunset_label: Cow<'static, str>,
    pub sun_golden_hour_label: Cow<'static, str>,
    pub sun_dusk_label: Cow<'static, str>,
    // Hotkeys tab
    pub default_hotkeys_title: Cow<'static, str>,
    pub default_hotkeys_desc: Cow<'static, str>,
    // Light Sensor
    pub sensor_poll_label: Cow<'static, str>,
    // About / Memory
    pub mem_ui_label: Cow<'static, str>,
    pub mem_worker_label: Cow<'static, str>,
    pub mem_total_label: Cow<'static, str>,
    pub mem_ws_unit: Cow<'static, str>,
    pub mem_private_unit: Cow<'static, str>,
    pub worker_mock_label: Cow<'static, str>,
    pub worker_connecting_label: Cow<'static, str>,
    pub generate_report_label: Cow<'static, str>,
    pub reenable_ddc_label: Cow<'static, str>,
    pub dismiss_label: Cow<'static, str>,
    pub hardware_rendering_label: Cow<'static, str>,
    pub language_label: Cow<'static, str>,
    pub language_system_label: Cow<'static, str>,
    pub confirm_reset_label: Cow<'static, str>,
    pub cancel_label: Cow<'static, str>,
    // Intro window, differentiated empty states, and About links
    pub intro_title: Cow<'static, str>,
    pub intro_instructions: Cow<'static, str>,
    pub intro_diagram_caption: Cow<'static, str>,
    pub intro_open_panel_label: Cow<'static, str>,
    pub intro_got_it_label: Cow<'static, str>,
    pub no_compatible_displays: Cow<'static, str>,
    pub empty_ddc_osd_hint: Cow<'static, str>,
    pub empty_all_hidden: Cow<'static, str>,
    pub empty_open_settings_label: Cow<'static, str>,
    pub troubleshooting_link_label: Cow<'static, str>,
    pub about_show_intro_label: Cow<'static, str>,
    // Time Adjustments tab
    pub time_transition_label: Cow<'static, str>,
    pub speed_instant_label: Cow<'static, str>,
    pub speed_slow_label: Cow<'static, str>,
    pub speed_medium_label: Cow<'static, str>,
    pub speed_fast_label: Cow<'static, str>,
    pub speed_very_fast_label: Cow<'static, str>,
    pub time_animate_label: Cow<'static, str>,
    pub time_sensor_mode_label: Cow<'static, str>,
    pub time_priority_sensor_fallback_label: Cow<'static, str>,
    pub time_priority_schedule_first_label: Cow<'static, str>,
    pub time_priority_schedule_caps_label: Cow<'static, str>,
    pub time_wake_catchup_label: Cow<'static, str>,
    pub time_monitors_label: Cow<'static, str>,
    pub time_offset_label: Cow<'static, str>,
    pub time_edit_label: Cow<'static, str>,
    pub sun_coords_edit_label: Cow<'static, str>,
    pub sun_get_location_label: Cow<'static, str>,
    pub time_startup_check_label: Cow<'static, str>,
    pub time_wake_window_label: Cow<'static, str>,
    pub time_animate_hint: Cow<'static, str>,
    pub time_priority_hint: Cow<'static, str>,
    pub time_idle_title: Cow<'static, str>,
    pub time_idle_enable_label: Cow<'static, str>,
    pub time_idle_timeout_label: Cow<'static, str>,
    pub time_idle_bright_label: Cow<'static, str>,
    pub time_idle_fs_label: Cow<'static, str>,
    pub time_idle_media_label: Cow<'static, str>,
    pub time_pause_fs_label: Cow<'static, str>,
    // Hotkeys tab
    pub hotkey_action_up_label: Cow<'static, str>,
    pub hotkey_action_contrast_up_label: Cow<'static, str>,
    pub hotkey_action_contrast_down_label: Cow<'static, str>,
    pub hotkey_action_volume_up_label: Cow<'static, str>,
    pub hotkey_action_volume_down_label: Cow<'static, str>,
    pub hotkey_action_toggle_mute_label: Cow<'static, str>,
    pub hotkey_action_set_input_label: Cow<'static, str>,
    pub hotkey_action_cycle_input_label: Cow<'static, str>,
    pub hotkey_action_set_vcp_label: Cow<'static, str>,
    pub hotkey_vcp_edit_label: Cow<'static, str>,
    pub active_monitor_label: Cow<'static, str>,
    pub hotkey_action_down_label: Cow<'static, str>,
    pub hotkey_action_set_label: Cow<'static, str>,
    pub hotkey_action_cycle_label: Cow<'static, str>,
    pub hotkey_action_toggle_panel_label: Cow<'static, str>,
    pub hotkey_action_displays_off_label: Cow<'static, str>,
    pub hotkey_esc_cancel_label: Cow<'static, str>,
    pub hotkey_press_keys_hint: Cow<'static, str>,
    pub hotkey_click_to_bind_label: Cow<'static, str>,
    pub all_displays_label: Cow<'static, str>,
    // Light Sensor plain-language error messages
    pub sensor_err_unavailable: Cow<'static, str>,
    pub sensor_err_permission_denied: Cow<'static, str>,
    pub sensor_err_disconnected: Cow<'static, str>,
    pub sensor_err_invalid_reading: Cow<'static, str>,
    pub sensor_err_read_failed: Cow<'static, str>,
    // Localized accessibility labels
    pub mute_label: Cow<'static, str>,
    pub monitor_fallback_label: Cow<'static, str>,
    pub move_up_label: Cow<'static, str>,
    pub move_down_label: Cow<'static, str>,
    pub vcp_code_label: Cow<'static, str>,
    pub time_rule_label: Cow<'static, str>,
    pub time_label: Cow<'static, str>,
    pub solar_trigger_label: Cow<'static, str>,
    pub remove_time_label: Cow<'static, str>,
    pub enabled_label: Cow<'static, str>,
    pub hotkey_label: Cow<'static, str>,
    pub hotkey_action_label: Cow<'static, str>,
    pub hotkey_target_label: Cow<'static, str>,
    pub hotkey_preset_label: Cow<'static, str>,
    pub hotkey_remove_label: Cow<'static, str>,
    pub overlay_title: Cow<'static, str>,
    pub decrease_label: Cow<'static, str>,
    pub increase_label: Cow<'static, str>,
    pub reset_confirm_prompt: Cow<'static, str>,
}

impl Default for PanelStrings {
    fn default() -> Self {
        Self {
            title: Cow::Borrowed("Twinkle Tray"),
            no_monitors: Cow::Borrowed("No monitors detected"),
            retry: Cow::Borrowed("Retry"),
            mock_suffix: Cow::Borrowed("Mock"),
            connecting_suffix: Cow::Borrowed("Connecting"),
            offline_suffix: Cow::Borrowed("Offline"),
            contrast_label: Cow::Borrowed("Contrast"),
            volume_label: Cow::Borrowed("Volume"),
            sdr_label: Cow::Borrowed("SDR White"),
            inputs_label: Cow::Borrowed("Inputs"),
            sleep_tooltip: Cow::Borrowed("Sleep displays"),
            link_tooltip: Cow::Borrowed("Link brightness"),
            refresh_tooltip: Cow::Borrowed("Refresh monitors"),
            settings_tooltip: Cow::Borrowed("Settings"),
            nav_general: Cow::Borrowed("General"),
            nav_monitors: Cow::Borrowed("Monitors"),
            nav_features: Cow::Borrowed("Features"),
            nav_time: Cow::Borrowed("Time Adjustments"),
            nav_hotkeys: Cow::Borrowed("Hotkeys"),
            nav_sensor: Cow::Borrowed("Light Sensor"),
            nav_about: Cow::Borrowed("About & Memory"),
            close_label: Cow::Borrowed("Close"),
            brightness_label: Cow::Borrowed("Brightness"),
            min_label: Cow::Borrowed("Min"),
            max_label: Cow::Borrowed("Max"),
            raw_label: Cow::Borrowed("Raw"),
            hide_label: Cow::Borrowed("Hide"),
            hidden_label: Cow::Borrowed("Hidden"),
            ddc_on_label: Cow::Borrowed("DDC On"),
            ddc_off_label: Cow::Borrowed("DDC Off"),
            hdr_sdr_label: Cow::Borrowed("HDR SDR"),
            gamma_label: Cow::Borrowed("Gamma"),
            extend_min_label: Cow::Borrowed("Extend Min"),
            add_rule_label: Cow::Borrowed("+ Add Rule"),
            enable_sensor_label: Cow::Borrowed("Enable Ambient Light Sensor"),
            sensor_source_label: Cow::Borrowed("Sensor Source"),
            sensor_windows_label: Cow::Borrowed("Windows"),
            sensor_fake_label: Cow::Borrowed("Fake"),
            min_lux_label: Cow::Borrowed("Min Lux"),
            max_lux_label: Cow::Borrowed("Max Lux"),
            min_bright_label: Cow::Borrowed("Min Bright"),
            max_bright_label: Cow::Borrowed("Max Bright"),
            no_rules_hint: Cow::Borrowed(
                "No scheduled time rules configured yet. Add a rule for time-of-day or sunrise/sunset.",
            ),
            about_subtitle: Cow::Borrowed(
                "Native Win32 + Direct2D + DirectWrite monitor brightness utility",
            ),
            memory_title: Cow::Borrowed("Live Memory Footprint"),
            current_reading_label: Cow::Borrowed("Current Reading"),
            unavailable_label: Cow::Borrowed("Unavailable"),
            storage_label: Cow::Borrowed("Data"),
            updates_title: Cow::Borrowed("Software Updates"),
            check_updates_label: Cow::Borrowed("Check for updates"),
            update_available_label: Cow::Borrowed("Update available"),
            up_to_date_label: Cow::Borrowed("Up to date"),
            sleep_action_label: Cow::Borrowed("Sleep action"),
            sleep_windows_label: Cow::Borrowed("Windows"),
            sleep_ddc_label: Cow::Borrowed("Monitor power"),
            tray_style_label: Cow::Borrowed("Tray icon"),
            tray_sun_label: Cow::Borrowed("Sun"),
            tray_percent_label: Cow::Borrowed("Percent"),
            open_settings_label: Cow::Borrowed("Open settings file"),
            reset_settings_label: Cow::Borrowed("Reset settings"),
            add_hotkey_label: Cow::Borrowed("+ Add Hotkey"),
            vcp_auto_label: Cow::Borrowed("VCP: Auto"),
            sun_fixed_label: Cow::Borrowed("Fixed"),
            hotkey_step_label: Cow::Borrowed("Hotkey Step"),
            hotkeys_break_linked_label: Cow::Borrowed("Hotkeys break linked levels"),
            overlay_timeout_label: Cow::Borrowed("Overlay"),
            taskbar_pos_label: Cow::Borrowed("Taskbar"),
            lat_label: Cow::Borrowed("Lat"),
            lon_label: Cow::Borrowed("Lon"),
            rename_label: Cow::Borrowed("Rename"),
            theme_label: Cow::Borrowed("Theme"),
            theme_system_label: Cow::Borrowed("System"),
            theme_dark_label: Cow::Borrowed("Dark"),
            theme_light_label: Cow::Borrowed("Light"),
            backdrop_label: Cow::Borrowed("Backdrop"),
            backdrop_mica_label: Cow::Borrowed("Mica"),
            backdrop_acrylic_label: Cow::Borrowed("Acrylic"),
            backdrop_solid_label: Cow::Borrowed("Solid"),
            overlay_style_label: Cow::Borrowed("Overlay Style"),
            overlay_win11_label: Cow::Borrowed("Win11"),
            overlay_classic_label: Cow::Borrowed("Classic"),
            disable_overlay_label: Cow::Borrowed("Disable overlay"),
            apply_brightness_startup_label: Cow::Borrowed("Apply brightness at startup"),
            auto_apply_brightness_label: Cow::Borrowed("Auto-apply brightness"),
            skip_auto_apply_label: Cow::Borrowed("Skip auto-apply to specific monitors"),
            ac_profile_label: Cow::Borrowed("Plugged in (AC) brightness profile"),
            ac_level_label: Cow::Borrowed("AC brightness (%)"),
            battery_profile_label: Cow::Borrowed("On battery brightness profile"),
            battery_level_label: Cow::Borrowed("Battery brightness (%)"),
            extend_min_bp_label: Cow::Borrowed("Ext. min %"),
            calibration_label: Cow::Borrowed("Calibration"),
            cal_add_label: Cow::Borrowed("+ Point"),
            cal_in_label: Cow::Borrowed("In"),
            cal_out_label: Cow::Borrowed("Out"),
            cal_reset_label: Cow::Borrowed("Reset"),
            taskbar_auto_label: Cow::Borrowed("Auto"),
            taskbar_bottom_label: Cow::Borrowed("Bottom"),
            taskbar_top_label: Cow::Borrowed("Top"),
            taskbar_left_label: Cow::Borrowed("Left"),
            taskbar_right_label: Cow::Borrowed("Right"),
            auto_launch_label: Cow::Borrowed("Launch at Windows startup"),
            linked_brightness_label: Cow::Borrowed("Linked brightness"),
            show_percentage_label: Cow::Borrowed("Show numeric percentage"),
            compact_panel_label: Cow::Borrowed("Compact panel layout"),
            hide_closed_lid_label: Cow::Borrowed("Hide closed laptop lid"),
            use_mock_label: Cow::Borrowed("Use mock monitors"),
            scroll_step_label: Cow::Borrowed("Scroll step (%)"),
            taskbar_scroll_label: Cow::Borrowed("Taskbar scroll"),
            taskbar_scroll_off_label: Cow::Borrowed("Off"),
            taskbar_scroll_tray_label: Cow::Borrowed("Tray icon"),
            taskbar_scroll_full_label: Cow::Borrowed("Taskbar"),
            invert_scroll_label: Cow::Borrowed("Invert scroll direction"),
            tray_middle_click_label: Cow::Borrowed("Tray middle-click"),
            tray_middle_none_label: Cow::Borrowed("None"),
            tray_middle_toggle_label: Cow::Borrowed("Toggle panel"),
            tray_middle_sleep_label: Cow::Borrowed("Sleep displays"),
            tray_middle_refresh_label: Cow::Borrowed("Refresh"),
            sort_by_layout_label: Cow::Borrowed("Sort by Windows display layout"),
            feat_contrast_title: Cow::Borrowed("Contrast"),
            feat_contrast_desc: Cow::Borrowed("Show expandable contrast slider for external displays"),
            feat_volume_title: Cow::Borrowed("Volume and Mute"),
            feat_volume_desc: Cow::Borrowed("Control monitor speaker volume and mute toggle"),
            feat_input_title: Cow::Borrowed("Input Source"),
            feat_input_desc: Cow::Borrowed("Show HDMI, DisplayPort, and USB-C input selector pills"),
            feat_power_title: Cow::Borrowed("Monitor Power"),
            feat_power_desc: Cow::Borrowed("Show per-monitor and footer power-off buttons"),
            feat_check_current_title: Cow::Borrowed("Check Current Values"),
            feat_check_current_desc: Cow::Borrowed(
                "Always get the latest values from the monitor when opening the brightness panel.",
            ),
            sun_sunrise_label: Cow::Borrowed("Sunrise"),
            sun_sunset_label: Cow::Borrowed("Sunset"),
            sun_golden_hour_label: Cow::Borrowed("Golden hr"),
            sun_dusk_label: Cow::Borrowed("Dusk"),
            default_hotkeys_title: Cow::Borrowed("Default Global Hotkeys"),
            default_hotkeys_desc: Cow::Borrowed(
                "Adjusts all visible monitors with compact overlay",
            ),
            sensor_poll_label: Cow::Borrowed("Poll"),
            mem_ui_label: Cow::Borrowed("App interface"),
            mem_worker_label: Cow::Borrowed("Monitor service"),
            mem_total_label: Cow::Borrowed("Total"),
            mem_ws_unit: Cow::Borrowed("MB active"),
            mem_private_unit: Cow::Borrowed("MB private"),
            worker_mock_label: Cow::Borrowed("fallback"),
            worker_connecting_label: Cow::Borrowed("offline"),
            generate_report_label: Cow::Borrowed("Generate Report"),
            reenable_ddc_label: Cow::Borrowed("Re-enable DDC/CI"),
            dismiss_label: Cow::Borrowed("Dismiss"),
            hardware_rendering_label: Cow::Borrowed("Hardware rendering (GPU)"),
            language_label: Cow::Borrowed("Language"),
            language_system_label: Cow::Borrowed("System language"),
            confirm_reset_label: Cow::Borrowed("Confirm reset"),
            cancel_label: Cow::Borrowed("Cancel"),
            intro_title: Cow::Borrowed("Hello, Twinkle Tray!"),
            intro_instructions: Cow::Borrowed(
                "The tray icon for Twinkle Tray is probably hidden, so you should move it to some place you can easily access it. See below for instructions.",
            ),
            intro_diagram_caption: Cow::Borrowed(
                "Click ^ in the taskbar, then drag the Twinkle Tray icon onto the taskbar.",
            ),
            intro_open_panel_label: Cow::Borrowed("Open Brightness Panel"),
            intro_got_it_label: Cow::Borrowed("Got it"),
            no_compatible_displays: Cow::Borrowed(
                "No compatible displays found. Please check that \"DDC/CI\" is enabled for your displays.",
            ),
            empty_ddc_osd_hint: Cow::Borrowed(
                "Open your monitor's on-screen menu (OSD) and enable DDC/CI, then click Retry.",
            ),
            empty_all_hidden: Cow::Borrowed("All displays are currently hidden in Settings."),
            empty_open_settings_label: Cow::Borrowed("Open Settings"),
            troubleshooting_link_label: Cow::Borrowed("DDC/CI Troubleshooting Guide"),
            about_show_intro_label: Cow::Borrowed("Show Intro Guide"),
            time_transition_label: Cow::Borrowed("Transition"),
            speed_instant_label: Cow::Borrowed("Instant"),
            speed_slow_label: Cow::Borrowed("Slow"),
            speed_medium_label: Cow::Borrowed("Normal"),
            speed_fast_label: Cow::Borrowed("Fast"),
            speed_very_fast_label: Cow::Borrowed("Very fast"),
            time_animate_label: Cow::Borrowed("Animate between times"),
            time_sensor_mode_label: Cow::Borrowed("Sensor Mode"),
            time_priority_sensor_fallback_label: Cow::Borrowed("Sensor + Fallback"),
            time_priority_schedule_first_label: Cow::Borrowed("Schedule First"),
            time_priority_schedule_caps_label: Cow::Borrowed("Schedule Caps"),
            time_wake_catchup_label: Cow::Borrowed("Wake Catch-up"),
            time_monitors_label: Cow::Borrowed("Monitors"),
            time_offset_label: Cow::Borrowed("Offset"),
            time_edit_label: Cow::Borrowed("Edit time"),
            sun_coords_edit_label: Cow::Borrowed("Edit solar coordinates"),
            sun_get_location_label: Cow::Borrowed("Get coordinates"),
            time_startup_check_label: Cow::Borrowed("Check at app startup"),
            time_wake_window_label: Cow::Borrowed("Wake Window"),
            time_animate_hint: Cow::Borrowed("Smoothly blends brightness between scheduled rules"),
            time_priority_hint: Cow::Borrowed(
                "Choose how ambient light sensor and schedule combine",
            ),
            time_idle_title: Cow::Borrowed("Idle Detection"),
            time_idle_enable_label: Cow::Borrowed("Dim displays when idle"),
            time_idle_timeout_label: Cow::Borrowed("Idle timeout"),
            time_idle_bright_label: Cow::Borrowed("Idle brightness"),
            time_idle_fs_label: Cow::Borrowed("Fullscreen apps block idle detection"),
            time_idle_media_label: Cow::Borrowed("Media blocks idle detection"),
            time_pause_fs_label: Cow::Borrowed("Pause schedule in fullscreen"),
            hotkey_action_up_label: Cow::Borrowed("Brightness +"),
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
            hotkey_action_down_label: Cow::Borrowed("Brightness −"),
            hotkey_action_set_label: Cow::Borrowed("Set Level"),
            hotkey_action_cycle_label: Cow::Borrowed("Cycle Presets"),
            hotkey_action_toggle_panel_label: Cow::Borrowed("Toggle Panel"),
            hotkey_action_displays_off_label: Cow::Borrowed("Displays Off"),
            hotkey_esc_cancel_label: Cow::Borrowed("Esc to cancel"),
            hotkey_press_keys_hint: Cow::Borrowed("Press keys here"),
            hotkey_click_to_bind_label: Cow::Borrowed("Click to bind"),
            all_displays_label: Cow::Borrowed("All Displays"),
            sensor_err_unavailable: Cow::Borrowed("No Windows ambient light sensors found"),
            sensor_err_permission_denied: Cow::Borrowed(
                "Sensor access blocked by privacy settings",
            ),
            sensor_err_disconnected: Cow::Borrowed("Ambient light sensor disconnected"),
            sensor_err_invalid_reading: Cow::Borrowed("Sensor returned an invalid light reading"),
            sensor_err_read_failed: Cow::Borrowed("Unable to read ambient light sensor"),
            mute_label: Cow::Borrowed("Mute"),
            monitor_fallback_label: Cow::Borrowed("Monitor"),
            move_up_label: Cow::Borrowed("Move up"),
            move_down_label: Cow::Borrowed("Move down"),
            vcp_code_label: Cow::Borrowed("VCP Code"),
            time_rule_label: Cow::Borrowed("Time rule"),
            time_label: Cow::Borrowed("Time"),
            solar_trigger_label: Cow::Borrowed("Solar trigger"),
            remove_time_label: Cow::Borrowed("Remove time"),
            enabled_label: Cow::Borrowed("Enabled"),
            hotkey_label: Cow::Borrowed("Hotkey"),
            hotkey_action_label: Cow::Borrowed("Action"),
            hotkey_target_label: Cow::Borrowed("Action Target"),
            hotkey_preset_label: Cow::Borrowed("Value"),
            hotkey_remove_label: Cow::Borrowed("Remove hotkey"),
            overlay_title: Cow::Borrowed("Brightness Overlay"),
            decrease_label: Cow::Borrowed("Decrease"),
            increase_label: Cow::Borrowed("Increase"),
            reset_confirm_prompt: Cow::Borrowed(
                "Reset all settings to defaults? Activate Confirm reset or Cancel.",
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SliderKind {
    Brightness,
    Contrast,
    Volume,
    Sdr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BannerSeverity {
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelBanner {
    pub severity: BannerSeverity,
    pub message: String,
    pub show_retry: bool,
    pub quarantined_monitor_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelHit {
    None,
    BannerRetry,
    BannerReenableDdc,
    BannerDismiss,
    BrightnessSlider(String),
    ContrastSlider(String),
    VolumeSlider(String),
    SdrSlider(String),
    MuteToggle(String),
    InputButton(String, u16),
    PowerButton(String),
    FeaturesToggle(String),
    FooterPowerButton,
    LinkButton,
    RefreshButton,
    SettingsButton,
    RetryButton,
    TroubleshootingLink,
    EmptyOpenSettings,
}

impl PanelHit {
    pub fn is_footer_button(&self) -> bool {
        matches!(
            self,
            Self::FooterPowerButton | Self::LinkButton | Self::RefreshButton | Self::SettingsButton
        )
    }

    pub fn slider_info(&self) -> Option<(&str, SliderKind)> {
        match self {
            Self::BrightnessSlider(id) => Some((id.as_str(), SliderKind::Brightness)),
            Self::ContrastSlider(id) => Some((id.as_str(), SliderKind::Contrast)),
            Self::VolumeSlider(id) => Some((id.as_str(), SliderKind::Volume)),
            Self::SdrSlider(id) => Some((id.as_str(), SliderKind::Sdr)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    General,
    Monitors,
    Features,
    TimeAdjustments,
    Hotkeys,
    LightSensor,
    About,
}

impl SettingsTab {
    pub const ALL: [SettingsTab; 7] = [
        SettingsTab::General,
        SettingsTab::Monitors,
        SettingsTab::Features,
        SettingsTab::TimeAdjustments,
        SettingsTab::Hotkeys,
        SettingsTab::LightSensor,
        SettingsTab::About,
    ];

    pub fn label(self, strings: &PanelStrings) -> &str {
        match self {
            SettingsTab::General => &strings.nav_general,
            SettingsTab::Monitors => &strings.nav_monitors,
            SettingsTab::Features => &strings.nav_features,
            SettingsTab::TimeAdjustments => &strings.nav_time,
            SettingsTab::Hotkeys => &strings.nav_hotkeys,
            SettingsTab::LightSensor => &strings.nav_sensor,
            SettingsTab::About => &strings.nav_about,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsHit {
    None,
    Tab(SettingsTab),
    // General
    LanguageSelector,
    LanguageOption(usize),
    ThemeSystem,
    ThemeDark,
    ThemeLight,
    BackdropMica,
    BackdropAcrylic,
    BackdropSolid,
    OverlayStyleWin11,
    OverlayStyleClassic,
    ToggleAutoLaunch,
    ToggleLinked,
    TogglePercentage,
    ToggleCompactPanel,
    ToggleHideClosedLid,
    ToggleHardwareRendering,
    ToggleMock,
    ToggleInvertScroll,
    ToggleDisableOverlay,
    ToggleApplyBrightnessAtStartup,
    ToggleAutoApplyBrightness,
    ToggleSkipAutoApplyMonitor(usize),
    ToggleAcBrightnessProfile,
    AcBrightnessMinus,
    AcBrightnessPlus,
    ToggleBatteryBrightnessProfile,
    BatteryBrightnessMinus,
    BatteryBrightnessPlus,
    TaskbarScrollOff,
    TaskbarScrollTrayOnly,
    TaskbarScrollFull,
    TrayMiddleClickCycle,
    ScrollMinus,
    ScrollPlus,
    OverlayTimeoutMinus,
    OverlayTimeoutPlus,
    TaskbarPosCycle,
    SleepActionWindows,
    SleepActionDdc,
    TrayStyleSun,
    TrayStylePercent,
    OpenSettingsFile,
    ResetSettings,
    ConfirmResetSettings,
    CancelResetSettings,
    DismissSettingsWarning,
    GenerateReport,
    // Monitors
    ToggleSortByWindowsLayout,
    MonitorsRetry,
    MonitorsTroubleshootingLink,
    MonitorDragHandle(usize),
    MonitorMoveUp(usize),
    MonitorMoveDown(usize),
    MonitorRename(usize),
    MonitorCycleVcp(usize),
    MonitorMinMinus(usize),
    MonitorMinPlus(usize),
    MonitorMaxMinus(usize),
    MonitorMaxPlus(usize),
    MonitorToggleHide(usize),
    MonitorToggleDisableDdc(usize),
    MonitorToggleHdrSdr(usize),
    MonitorToggleGamma(usize),
    MonitorToggleExtendMin(usize),
    MonitorExtMinBpMinus(usize),
    MonitorExtMinBpPlus(usize),
    MonitorCalAdd(usize),
    MonitorCalInputMinus(usize),
    MonitorCalInputPlus(usize),
    MonitorCalOutputMinus(usize),
    MonitorCalOutputPlus(usize),
    MonitorCalRemove(usize),
    MonitorCalReset(usize),
    MonitorClearQuarantine(usize),
    // Features
    ToggleFeatureContrast,
    ToggleFeatureVolume,
    ToggleFeatureInput,
    ToggleFeaturePower,
    ToggleCheckCurrentValues,
    // Time Adjustments
    TimeRuleTimeMinus(usize),
    TimeRuleEditTime(usize),
    TimeRuleTimePlus(usize),
    TimeRuleBrightMinus(usize),
    TimeRuleBrightPlus(usize),
    TimeRuleCycleSun(usize),
    TimeRuleMonitorsToggle(usize),
    TimeRuleMonitorMinus(usize, usize),
    TimeRuleMonitorPlus(usize, usize),
    TimeRuleMonitorReset(usize, usize),
    TimeRuleToggle(usize),
    TimeRuleRemove(usize),
    TimeRuleAdd,
    SunCalcLatMinus,
    SunCalcLatPlus,
    SunCalcLonMinus,
    SunCalcLonPlus,
    SunCalcEditCoords,
    TimeSpeedCycle,
    TimeToggleAnimate,
    TimeToggleStartupCheck,
    TimeToggleWakeCatchup,
    TimeWakeWindowMinus,
    TimeWakeWindowPlus,
    TimePriorityCycle,
    TimeToggleIdleDetection,
    TimeIdleTimeoutMinus,
    TimeIdleTimeoutPlus,
    TimeIdleBrightnessMinus,
    TimeIdleBrightnessPlus,
    TimeToggleIdleBlockFullscreen,
    TimeToggleIdleBlockMedia,
    TimeTogglePauseFullscreen,
    // Hotkeys
    HotkeyBadge(usize),
    HotkeyToggle(usize),
    HotkeyCycleAction(usize),
    HotkeyCycleTarget(usize),
    HotkeyPresetMinus(usize),
    HotkeyEditVcp(usize),
    HotkeyPresetPlus(usize),
    HotkeyRemove(usize),
    HotkeyAdd,
    HotkeyStepMinus,
    HotkeyStepPlus,
    ToggleHotkeysBreakLinked,
    // Light Sensor
    ToggleLightSensor,
    SensorSourceWindows,
    SensorSourceFake,
    SensorMinLuxMinus,
    SensorMinLuxPlus,
    SensorMaxLuxMinus,
    SensorMaxLuxPlus,
    SensorMinBrightMinus,
    SensorMinBrightPlus,
    SensorMaxBrightMinus,
    SensorMaxBrightPlus,
    // About / Updater
    AboutGitHubLink,
    AboutTroubleshootingLink,
    AboutShowIntro,
    CheckOrApplyUpdate,
    CloseButton,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntroHit {
    None,
    OpenPanel,
    Dismiss,
}

#[derive(Debug, Clone)]
pub struct IntroLayout {
    pub width: f32,
    pub height: f32,
    pub is_rtl: bool,
    pub header_icon_center: D2D_POINT_2F,
    pub title_rect: D2D_RECT_F,
    pub instructions_rect: D2D_RECT_F,
    pub diagram_card: D2D_RECT_F,
    pub diagram_caption_rect: D2D_RECT_F,
    pub open_panel_btn: D2D_RECT_F,
    pub dismiss_btn: D2D_RECT_F,
}

impl IntroLayout {
    pub fn compute(width: f32, height: f32, text_scale: f32, is_rtl: bool) -> Self {
        let ts = text_scale.clamp(1.0, 2.25);
        let pad_x = 24.0;
        let pad_top = 20.0;
        let pad_bottom = 20.0;
        let content_left = pad_x;
        let content_right = (width - pad_x).max(content_left + 120.0);

        let title_h = (30.0 * ts).round();
        let header_icon_center = D2D_POINT_2F {
            x: content_left + 14.0,
            y: pad_top + title_h * 0.5,
        };
        let title_rect = rect(
            content_left + 34.0,
            pad_top,
            content_right,
            pad_top + title_h,
        );

        let instr_top = title_rect.bottom + 8.0;
        let instr_h = (58.0 * ts).round();
        let instructions_rect = rect(content_left, instr_top, content_right, instr_top + instr_h);

        let btn_h = (32.0 * ts).round().max(MIN_TARGET_SIZE_DIP);
        let btn_top = (height - pad_bottom - btn_h).max(instructions_rect.bottom + 90.0);
        let btn_bottom = btn_top + btn_h;

        let diagram_top = instructions_rect.bottom + 12.0;
        let diagram_bottom = (btn_top - 16.0).max(diagram_top + 120.0);
        let diagram_card = rect(content_left, diagram_top, content_right, diagram_bottom);
        let caption_h = (32.0 * ts).round();
        let diagram_caption_rect = rect(
            diagram_card.left + 12.0,
            (diagram_card.bottom - caption_h - 6.0).max(diagram_card.top + 8.0),
            diagram_card.right - 12.0,
            diagram_card.bottom - 6.0,
        );

        let avail_btn_w = (content_right - content_left).max(120.0);
        let btn_gap = 10.0;
        let mut dismiss_w = (96.0 * ts).round().max(MIN_TARGET_SIZE_DIP);
        let mut open_w = (176.0 * ts).round().max(MIN_TARGET_SIZE_DIP);
        if open_w + btn_gap + dismiss_w > avail_btn_w {
            let scale_down = (avail_btn_w - btn_gap) / (open_w + dismiss_w);
            open_w = (open_w * scale_down).floor().max(MIN_TARGET_SIZE_DIP);
            dismiss_w = (avail_btn_w - btn_gap - open_w).max(MIN_TARGET_SIZE_DIP);
        }
        let dismiss_btn = rect(
            content_right - dismiss_w,
            btn_top,
            content_right,
            btn_bottom,
        );
        let open_panel_btn = rect(
            (dismiss_btn.left - btn_gap - open_w).max(content_left),
            btn_top,
            dismiss_btn.left - btn_gap,
            btn_bottom,
        );

        let (
            header_icon_center,
            title_rect,
            instructions_rect,
            diagram_card,
            diagram_caption_rect,
            open_panel_btn,
            dismiss_btn,
        ) = if is_rtl {
            (
                mirror_point(header_icon_center, width, true),
                mirror_rect(title_rect, width, true),
                mirror_rect(instructions_rect, width, true),
                mirror_rect(diagram_card, width, true),
                mirror_rect(diagram_caption_rect, width, true),
                mirror_rect(open_panel_btn, width, true),
                mirror_rect(dismiss_btn, width, true),
            )
        } else {
            (
                header_icon_center,
                title_rect,
                instructions_rect,
                diagram_card,
                diagram_caption_rect,
                open_panel_btn,
                dismiss_btn,
            )
        };

        Self {
            width,
            height,
            is_rtl,
            header_icon_center,
            title_rect,
            instructions_rect,
            diagram_card,
            diagram_caption_rect,
            open_panel_btn,
            dismiss_btn,
        }
    }

    pub fn hit_test(&self, x: f32, y: f32) -> IntroHit {
        if hit_rect(self.dismiss_btn, x, y) {
            return IntroHit::Dismiss;
        }
        if hit_rect(self.open_panel_btn, x, y) {
            return IntroHit::OpenPanel;
        }
        IntroHit::None
    }

    pub fn focus_order(&self) -> Vec<(IntroHit, D2D_RECT_F)> {
        vec![
            (IntroHit::OpenPanel, self.open_panel_btn),
            (IntroHit::Dismiss, self.dismiss_btn),
        ]
    }
}

pub struct IntroRenderState<'a> {
    pub strings: &'a PanelStrings,
    pub hovered: IntroHit,
    pub pressed: IntroHit,
    pub focused: IntroHit,
    pub show_focus_ring: bool,
    pub backdrop_transparent: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct SliderRect {
    pub hit: D2D_RECT_F,
    pub track_left: f32,
    pub track_right: f32,
    pub center_y: f32,
    pub is_rtl: bool,
}

impl SliderRect {
    pub fn value_from_x(&self, x: f32) -> u8 {
        let span = (self.track_right - self.track_left).max(1.0);
        let t = if self.is_rtl {
            ((self.track_right - x) / span).clamp(0.0, 1.0)
        } else {
            ((x - self.track_left) / span).clamp(0.0, 1.0)
        };
        (t * 100.0).round() as u8
    }

    pub fn mirrored(&self, container_width: f32, is_rtl: bool) -> Self {
        if !is_rtl {
            return *self;
        }
        let new_left = container_width - self.track_right;
        let new_right = container_width - self.track_left;
        Self {
            hit: mirror_rect(self.hit, container_width, true),
            track_left: new_left,
            track_right: new_right,
            center_y: self.center_y,
            is_rtl: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct InputPillLayout {
    pub code: u16,
    pub label: String,
    pub rect: D2D_RECT_F,
}

#[derive(Debug, Clone)]
pub struct MonitorRowLayout {
    pub monitor_id: String,
    pub icon_center: D2D_POINT_2F,
    pub name_rect: D2D_RECT_F,
    pub badge_rect: D2D_RECT_F,
    pub power_btn_rect: Option<D2D_RECT_F>,
    pub features_toggle_rect: Option<D2D_RECT_F>,
    pub brightness_slider: SliderRect,
    pub value_rect: D2D_RECT_F,
    pub contrast_slider: Option<SliderRect>,
    pub contrast_value_rect: Option<D2D_RECT_F>,
    pub contrast_icon_center: Option<D2D_POINT_2F>,
    pub volume_slider: Option<SliderRect>,
    pub volume_value_rect: Option<D2D_RECT_F>,
    pub mute_btn_rect: Option<D2D_RECT_F>,
    pub sdr_slider: Option<SliderRect>,
    pub sdr_value_rect: Option<D2D_RECT_F>,
    pub sdr_icon_center: Option<D2D_POINT_2F>,
    pub input_pills: Vec<InputPillLayout>,
    pub inputs_label_rect: Option<D2D_RECT_F>,
}

#[derive(Debug, Clone)]
pub struct PanelLayout {
    pub width: f32,
    pub height: f32,
    pub compact: bool,
    pub is_rtl: bool,
    pub text_scale: f32,
    pub viewport: D2D_RECT_F,
    pub scroll_y: f32,
    pub max_scroll: f32,
    pub banner_rect: Option<D2D_RECT_F>,
    pub banner_msg_rect: Option<D2D_RECT_F>,
    pub banner_retry_rect: Option<D2D_RECT_F>,
    pub banner_reenable_rect: Option<D2D_RECT_F>,
    pub banner_dismiss_rect: Option<D2D_RECT_F>,
    pub rows: Vec<MonitorRowLayout>,
    pub empty_reason: Option<EmptyDisplayReason>,
    pub empty_retry_rect: Option<D2D_RECT_F>,
    pub empty_troubleshoot_rect: Option<D2D_RECT_F>,
    pub empty_settings_rect: Option<D2D_RECT_F>,
    pub footer_rect: D2D_RECT_F,
    pub footer_dot_center: D2D_POINT_2F,
    pub footer_title_rect: D2D_RECT_F,
    pub power_btn: D2D_RECT_F,
    pub link_btn: D2D_RECT_F,
    pub refresh_btn: D2D_RECT_F,
    pub settings_btn: D2D_RECT_F,
}

/// Computes the Brightness Panel DIP width scaled smoothly for Windows `TextScaleFactor`.
pub fn panel_width_for_text_scale(text_scale: f32) -> f32 {
    let ts = text_scale.clamp(1.0, 2.25);
    (PANEL_WIDTH_DIP * (1.0 + (ts - 1.0) * 0.35)).min(500.0)
}

fn offset_rect_y(r: D2D_RECT_F, dy: f32) -> D2D_RECT_F {
    rect(r.left, r.top + dy, r.right, r.bottom + dy)
}

fn offset_slider_y(s: SliderRect, dy: f32) -> SliderRect {
    SliderRect {
        hit: offset_rect_y(s.hit, dy),
        track_left: s.track_left,
        track_right: s.track_right,
        center_y: s.center_y + dy,
        is_rtl: s.is_rtl,
    }
}

fn offset_point_y(p: D2D_POINT_2F, dy: f32) -> D2D_POINT_2F {
    D2D_POINT_2F {
        x: p.x,
        y: p.y + dy,
    }
}

impl PanelLayout {
    pub fn compute_with_settings(
        width: f32,
        monitors: &[MonitorInfo],
        expanded_features: &HashSet<String>,
        settings: &AppSettings,
    ) -> Self {
        Self::compute_with_banner(width, monitors, expanded_features, settings, None)
    }

    pub fn compute_with_banner(
        width: f32,
        monitors: &[MonitorInfo],
        expanded_features: &HashSet<String>,
        settings: &AppSettings,
        banner: Option<&PanelBanner>,
    ) -> Self {
        let all_indices: Vec<usize> = (0..monitors.len()).collect();
        Self::compute_for_indices(
            width,
            monitors,
            &all_indices,
            expanded_features,
            settings,
            banner,
        )
    }

    pub fn compute_for_indices(
        width: f32,
        monitors: &[MonitorInfo],
        visible_indices: &[usize],
        expanded_features: &HashSet<String>,
        settings: &AppSettings,
        banner: Option<&PanelBanner>,
    ) -> Self {
        Self::compute_for_indices_with_options(
            width,
            monitors,
            visible_indices,
            expanded_features,
            settings,
            banner,
            1.0,
            None,
            0.0,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compute_for_indices_with_options(
        width: f32,
        monitors: &[MonitorInfo],
        visible_indices: &[usize],
        expanded_features: &HashSet<String>,
        settings: &AppSettings,
        banner: Option<&PanelBanner>,
        text_scale: f32,
        max_height: Option<f32>,
        scroll_y: f32,
        is_rtl: bool,
    ) -> Self {
        let ts = text_scale.clamp(1.0, 2.25);
        let compact = settings.compact_panel;
        let show_percentage = settings.show_percentage;
        let mut y = if compact { 12.0 } else { PANEL_PAD_TOP };
        let mut rows = Vec::with_capacity(visible_indices.len());
        let content_left = PANEL_PAD_X;
        let content_right = width - PANEL_PAD_X;

        let mut banner_rect = None;
        let mut banner_msg_rect = None;
        let mut banner_retry_rect = None;
        let mut banner_reenable_rect = None;
        let mut banner_dismiss_rect = None;

        if let Some(b) = banner {
            let msg_h = (42.0 * ts).round();
            let msg_top = y + 6.0;
            let msg_r = rect(
                content_left + 8.0,
                msg_top,
                content_right - 8.0,
                msg_top + msg_h,
            );
            let btn_h = (MIN_TARGET_SIZE_DIP * ts).round().max(MIN_TARGET_SIZE_DIP);
            let mut flow = FlowRow::new(
                content_left + 8.0,
                content_right - 8.0,
                msg_r.bottom + 6.0,
                6.0,
                6.0,
            );
            if b.show_retry {
                banner_retry_rect = Some(flow.place((58.0 * ts).round(), btn_h));
            }
            if !b.quarantined_monitor_ids.is_empty() {
                banner_reenable_rect = Some(flow.place((118.0 * ts).round(), btn_h));
            }
            banner_dismiss_rect = Some(flow.place((62.0 * ts).round(), btn_h));
            let br = rect(content_left, y, content_right, flow.bottom() + 6.0);
            banner_msg_rect = Some(msg_r);
            banner_rect = Some(br);
            y = br.bottom + 10.0;
        }
        let base_row_h = if compact {
            MONITOR_ROW_HEIGHT_COMPACT
        } else {
            MONITOR_ROW_HEIGHT
        };
        let row_gap = if compact {
            MONITOR_GAP_COMPACT
        } else {
            MONITOR_GAP
        };

        let empty_reason = classify_panel_empty_state(monitors, visible_indices, settings);
        let mut empty_retry_rect = None;
        let mut empty_troubleshoot_rect = None;
        let mut empty_settings_rect = None;

        if let Some(reason) = empty_reason {
            let empty_base = banner_rect
                .map(|b| b.bottom + 10.0)
                .unwrap_or(PANEL_PAD_TOP);
            let content_w = (content_right - content_left).max(80.0);
            let btn_h = if ts <= 1.001 {
                30.0
            } else {
                scaled_control_height(ts).max(30.0)
            };
            let link_h = if ts <= 1.001 {
                26.0
            } else {
                scaled_control_height(ts).max(26.0)
            };
            let msg_h = (44.0 * ts).round();
            let retry_solo_w = (104.0 * ts).round().min(content_w);
            match reason {
                EmptyDisplayReason::NoDisplays => {
                    let msg_bottom = empty_base + 30.0 + msg_h;
                    let btn_top = msg_bottom + 8.0;
                    empty_retry_rect = Some(rect(
                        (width - retry_solo_w) * 0.5,
                        btn_top,
                        (width + retry_solo_w) * 0.5,
                        btn_top + btn_h,
                    ));
                    y = btn_top + btn_h + 10.0;
                }
                EmptyDisplayReason::NoCompatibleDisplays => {
                    let hint_top = empty_base + 30.0 + msg_h;
                    let hint_h = (44.0 * ts).round();
                    let hint_bottom = hint_top + hint_h + 4.0;
                    let btn_top = hint_bottom + 8.0;
                    empty_retry_rect = Some(rect(
                        (width - retry_solo_w) * 0.5,
                        btn_top,
                        (width + retry_solo_w) * 0.5,
                        btn_top + btn_h,
                    ));
                    let link_top = btn_top + btn_h + 6.0;
                    empty_troubleshoot_rect = Some(rect(
                        content_left,
                        link_top,
                        content_right,
                        link_top + link_h,
                    ));
                    y = link_top + link_h + 6.0;
                }
                EmptyDisplayReason::AllDisplaysHidden => {
                    let msg_bottom = empty_base + 26.0 + msg_h;
                    let btn_top = msg_bottom + 8.0;
                    let settings_w = (128.0 * ts).round().min(content_w);
                    let retry_w = (82.0 * ts).round().min(content_w);
                    let gap = 8.0;
                    let total_w = settings_w + gap + retry_w;
                    if total_w <= content_w {
                        let start_x = ((width - total_w) * 0.5).max(content_left);
                        empty_settings_rect = Some(rect(
                            start_x,
                            btn_top,
                            start_x + settings_w,
                            btn_top + btn_h,
                        ));
                        empty_retry_rect = Some(rect(
                            start_x + settings_w + gap,
                            btn_top,
                            start_x + settings_w + gap + retry_w,
                            btn_top + btn_h,
                        ));
                        y = btn_top + btn_h + 10.0;
                    } else {
                        let s_left = ((width - settings_w) * 0.5).max(content_left);
                        empty_settings_rect = Some(rect(
                            s_left,
                            btn_top,
                            (s_left + settings_w).min(content_right),
                            btn_top + btn_h,
                        ));
                        let r_top = btn_top + btn_h + 6.0;
                        let r_left = ((width - retry_w) * 0.5).max(content_left);
                        empty_retry_rect = Some(rect(
                            r_left,
                            r_top,
                            (r_left + retry_w).min(content_right),
                            r_top + btn_h,
                        ));
                        y = r_top + btn_h + 10.0;
                    }
                }
            }
        } else {
            for (idx, &mon_idx) in visible_indices.iter().enumerate() {
                let Some(m) = monitors.get(mon_idx) else {
                    continue;
                };
                if idx > 0 {
                    y += row_gap;
                }

                let has_contrast = settings.enable_contrast && m.supports_contrast;
                let has_volume = settings.enable_volume && m.supports_volume;
                let has_inputs =
                    settings.enable_input_switch && m.supports_input && !m.inputs.is_empty();
                let has_sdr = m.is_hdr;
                let has_power = settings.enable_power && m.supports_power;
                let has_any_feature = has_contrast || has_volume || has_inputs || has_sdr;
                let expanded = has_any_feature && expanded_features.contains(&m.id);

                let badge_text = monitor_badge_text(m, settings);
                let base_badge_w = match badge_text {
                    "DDC/CI" => 46.0,
                    "GAMMA" => 48.0,
                    _ => 34.0,
                };
                let badge_w = (base_badge_w * ts).round();
                let badge_half_h = (8.0 * ts).round();
                let name_half_h = (12.0 * ts).round();
                let header_half_h = name_half_h.max(badge_half_h).max(12.0);
                let base_header_offset = if compact { 11.0 } else { 14.0 };
                let header_cy = if ts <= 1.001 {
                    y + base_header_offset
                } else {
                    y + base_header_offset.max(header_half_h)
                };
                let icon_center = D2D_POINT_2F {
                    x: content_left + 11.0,
                    y: header_cy,
                };

                let mut right_cursor = content_right;
                let features_toggle_rect = if has_any_feature {
                    let r = rect(
                        right_cursor - 24.0,
                        header_cy - 12.0,
                        right_cursor,
                        header_cy + 12.0,
                    );
                    right_cursor -= 28.0;
                    Some(r)
                } else {
                    None
                };

                let power_btn_rect = if has_power {
                    let r = rect(
                        right_cursor - 24.0,
                        header_cy - 12.0,
                        right_cursor,
                        header_cy + 12.0,
                    );
                    right_cursor -= 28.0;
                    Some(r)
                } else {
                    None
                };

                let badge_rect = rect(
                    (right_cursor - badge_w).max(content_left + 80.0),
                    header_cy - badge_half_h,
                    right_cursor,
                    header_cy + badge_half_h,
                );
                let name_rect = rect(
                    content_left + 29.0,
                    header_cy - name_half_h,
                    (badge_rect.left - 8.0).max(content_left + 50.0),
                    header_cy + name_half_h,
                );

                let val_half_h = (16.0 * ts).round();
                let header_bottom = header_cy + header_half_h;
                let base_slider_cy =
                    y + (if compact { 38.0 } else { 46.0 }) * (1.0 + (ts - 1.0) * 0.45);
                let slider_cy = if ts <= 1.001 {
                    base_slider_cy
                } else {
                    base_slider_cy.max(header_bottom + val_half_h.max(14.0) + 4.0)
                };
                let val_w = if !show_percentage {
                    0.0
                } else if compact {
                    (38.0 * ts).round()
                } else {
                    (52.0 * ts).round()
                };
                let slider_gap = if show_percentage { 8.0 } else { 0.0 };
                let track_left = content_left + 7.0;
                let track_right = (content_right - val_w - slider_gap - 7.0).max(track_left + 40.0);

                let brightness_slider = SliderRect {
                    hit: rect(
                        content_left,
                        slider_cy - 14.0,
                        content_right - val_w - slider_gap * 0.5,
                        slider_cy + 14.0,
                    ),
                    track_left,
                    track_right,
                    center_y: slider_cy,
                    is_rtl: false,
                };
                let value_rect = rect(
                    content_right - val_w + 2.0,
                    slider_cy - val_half_h,
                    content_right + 4.0,
                    slider_cy + val_half_h,
                );

                let scaled_base_row_h = (base_row_h * (1.0 + (ts - 1.0) * 0.55))
                    .round()
                    .max((value_rect.bottom - y) + 4.0)
                    .max((brightness_slider.hit.bottom - y) + 4.0);
                let scaled_feat_row_h = (MONITOR_FEATURE_ROW_HEIGHT * ts)
                    .round()
                    .max(MIN_TARGET_SIZE_DIP + 6.0);
                let feat_val_half_h = (12.0 * ts).round();
                let mut fy = y + scaled_base_row_h;
                let mut contrast_slider = None;
                let mut contrast_value_rect = None;
                let mut contrast_icon_center = None;
                let mut volume_slider = None;
                let mut volume_value_rect = None;
                let mut mute_btn_rect = None;
                let mut sdr_slider = None;
                let mut sdr_value_rect = None;
                let mut sdr_icon_center = None;
                let mut input_pills = Vec::new();
                let mut inputs_label_rect = None;

                if expanded {
                    if has_contrast {
                        let cy = fy + scaled_feat_row_h * 0.5 - 2.0;
                        let c_track_left = content_left + 32.0;
                        contrast_slider = Some(SliderRect {
                            hit: rect(
                                content_left + 24.0,
                                cy - 12.0,
                                content_right - val_w - slider_gap * 0.5,
                                cy + 12.0,
                            ),
                            track_left: c_track_left,
                            track_right,
                            center_y: cy,
                            is_rtl: false,
                        });
                        contrast_value_rect = Some(rect(
                            content_right - val_w,
                            cy - feat_val_half_h,
                            content_right + 2.0,
                            cy + feat_val_half_h,
                        ));
                        contrast_icon_center = Some(D2D_POINT_2F {
                            x: content_left + 11.0,
                            y: cy,
                        });
                        fy += scaled_feat_row_h;
                    }

                    if has_volume {
                        let cy = fy + scaled_feat_row_h * 0.5 - 2.0;
                        let v_track_left = content_left + 32.0;
                        mute_btn_rect = Some(rect(
                            content_left - 1.0,
                            cy - 12.0,
                            content_left + 23.0,
                            cy + 12.0,
                        ));
                        volume_slider = Some(SliderRect {
                            hit: rect(
                                content_left + 24.0,
                                cy - 12.0,
                                content_right - val_w - slider_gap * 0.5,
                                cy + 12.0,
                            ),
                            track_left: v_track_left,
                            track_right,
                            center_y: cy,
                            is_rtl: false,
                        });
                        volume_value_rect = Some(rect(
                            content_right - val_w,
                            cy - feat_val_half_h,
                            content_right + 2.0,
                            cy + feat_val_half_h,
                        ));
                        fy += scaled_feat_row_h;
                    }

                    if has_sdr {
                        let cy = fy + scaled_feat_row_h * 0.5 - 2.0;
                        let s_track_left = content_left + 32.0;
                        sdr_slider = Some(SliderRect {
                            hit: rect(
                                content_left + 24.0,
                                cy - 12.0,
                                content_right - val_w - slider_gap * 0.5,
                                cy + 12.0,
                            ),
                            track_left: s_track_left,
                            track_right,
                            center_y: cy,
                            is_rtl: false,
                        });
                        sdr_value_rect = Some(rect(
                            content_right - val_w - 6.0,
                            cy - feat_val_half_h,
                            content_right + 4.0,
                            cy + feat_val_half_h,
                        ));
                        sdr_icon_center = Some(D2D_POINT_2F {
                            x: content_left + 11.0,
                            y: cy,
                        });
                        fy += scaled_feat_row_h;
                    }

                    if has_inputs {
                        fy += INPUT_SECTION_PAD_Y;
                        let pill_h = (INPUT_PILL_HEIGHT * ts).round().max(MIN_TARGET_SIZE_DIP);
                        let inputs_lbl_w = (30.0 * ts)
                            .round()
                            .min((content_right - content_left) * 0.35);
                        let pill_left_start = content_left + inputs_lbl_w + 2.0;
                        inputs_label_rect = Some(rect(
                            content_left,
                            fy,
                            content_left + inputs_lbl_w,
                            fy + pill_h,
                        ));
                        let mut flow = FlowRow::new(
                            pill_left_start,
                            content_right,
                            fy,
                            INPUT_PILL_GAP,
                            INPUT_PILL_GAP,
                        );
                        let max_pill_w = (content_right - pill_left_start).max(44.0);
                        for inp in &m.inputs {
                            let label_w = ((inp.label.chars().count() as f32 * 6.8 + 16.0) * ts)
                                .clamp((44.0 * ts).min(max_pill_w), max_pill_w);
                            input_pills.push(InputPillLayout {
                                code: inp.code,
                                label: inp.label.clone(),
                                rect: flow.place(label_w, pill_h),
                            });
                        }
                        fy = flow.bottom() + INPUT_SECTION_PAD_Y;
                    }
                }

                rows.push(MonitorRowLayout {
                    monitor_id: m.id.clone(),
                    icon_center,
                    name_rect,
                    badge_rect,
                    power_btn_rect,
                    features_toggle_rect,
                    brightness_slider,
                    value_rect,
                    contrast_slider,
                    contrast_value_rect,
                    contrast_icon_center,
                    volume_slider,
                    volume_value_rect,
                    mute_btn_rect,
                    sdr_slider,
                    sdr_value_rect,
                    sdr_icon_center,
                    input_pills,
                    inputs_label_rect,
                });

                y = fy;
            }
        }

        let unclamped_content_h = y + if compact { 8.0 } else { PANEL_PAD_BOTTOM };
        let unclamped_total_h = unclamped_content_h + FOOTER_HEIGHT_DIP;
        let total_height = match max_height {
            Some(mh) if mh > FOOTER_HEIGHT_DIP + 40.0 => unclamped_total_h.min(mh),
            _ => unclamped_total_h,
        };
        let footer_top = total_height - FOOTER_HEIGHT_DIP;
        let viewport = rect(0.0, 0.0, width, footer_top);
        let max_scroll = (unclamped_content_h - footer_top).max(0.0);
        let clamped_scroll = scroll_y.clamp(0.0, max_scroll);
        if clamped_scroll > 0.0 {
            let dy = -clamped_scroll;
            banner_rect = banner_rect.map(|r| offset_rect_y(r, dy));
            banner_msg_rect = banner_msg_rect.map(|r| offset_rect_y(r, dy));
            banner_retry_rect = banner_retry_rect.map(|r| offset_rect_y(r, dy));
            banner_reenable_rect = banner_reenable_rect.map(|r| offset_rect_y(r, dy));
            banner_dismiss_rect = banner_dismiss_rect.map(|r| offset_rect_y(r, dy));
            empty_retry_rect = empty_retry_rect.map(|r| offset_rect_y(r, dy));
            empty_troubleshoot_rect = empty_troubleshoot_rect.map(|r| offset_rect_y(r, dy));
            empty_settings_rect = empty_settings_rect.map(|r| offset_rect_y(r, dy));
            for row in &mut rows {
                row.icon_center = offset_point_y(row.icon_center, dy);
                row.name_rect = offset_rect_y(row.name_rect, dy);
                row.badge_rect = offset_rect_y(row.badge_rect, dy);
                row.power_btn_rect = row.power_btn_rect.map(|r| offset_rect_y(r, dy));
                row.features_toggle_rect = row.features_toggle_rect.map(|r| offset_rect_y(r, dy));
                row.brightness_slider = offset_slider_y(row.brightness_slider, dy);
                row.value_rect = offset_rect_y(row.value_rect, dy);
                row.contrast_slider = row.contrast_slider.map(|s| offset_slider_y(s, dy));
                row.contrast_value_rect = row.contrast_value_rect.map(|r| offset_rect_y(r, dy));
                row.contrast_icon_center = row.contrast_icon_center.map(|p| offset_point_y(p, dy));
                row.volume_slider = row.volume_slider.map(|s| offset_slider_y(s, dy));
                row.volume_value_rect = row.volume_value_rect.map(|r| offset_rect_y(r, dy));
                row.mute_btn_rect = row.mute_btn_rect.map(|r| offset_rect_y(r, dy));
                row.sdr_slider = row.sdr_slider.map(|s| offset_slider_y(s, dy));
                row.sdr_value_rect = row.sdr_value_rect.map(|r| offset_rect_y(r, dy));
                row.sdr_icon_center = row.sdr_icon_center.map(|p| offset_point_y(p, dy));
                row.inputs_label_rect = row.inputs_label_rect.map(|r| offset_rect_y(r, dy));
                for pill in &mut row.input_pills {
                    pill.rect = offset_rect_y(pill.rect, dy);
                }
            }
        }
        let footer_rect = rect(0.0, footer_top, width, total_height);

        let btn_size = 30.0;
        let btn_gap = 4.0;
        let btn_top = footer_top + (FOOTER_HEIGHT_DIP - btn_size) * 0.5;
        let mut settings_btn = rect(
            width - 14.0 - btn_size,
            btn_top,
            width - 14.0,
            btn_top + btn_size,
        );
        let mut refresh_btn = rect(
            settings_btn.left - btn_gap - btn_size,
            btn_top,
            settings_btn.left - btn_gap,
            btn_top + btn_size,
        );
        let mut link_btn = rect(
            refresh_btn.left - btn_gap - btn_size,
            btn_top,
            refresh_btn.left - btn_gap,
            btn_top + btn_size,
        );
        let mut power_btn = rect(
            link_btn.left - btn_gap - btn_size,
            btn_top,
            link_btn.left - btn_gap,
            btn_top + btn_size,
        );
        let mut footer_dot_center = D2D_POINT_2F {
            x: 22.0,
            y: footer_top + FOOTER_HEIGHT_DIP * 0.5,
        };
        let mut footer_title_rect = rect(33.0, footer_top, power_btn.left - 6.0, total_height);

        if is_rtl {
            banner_rect = banner_rect.map(|r| mirror_rect(r, width, true));
            banner_msg_rect = banner_msg_rect.map(|r| mirror_rect(r, width, true));
            banner_retry_rect = banner_retry_rect.map(|r| mirror_rect(r, width, true));
            banner_reenable_rect = banner_reenable_rect.map(|r| mirror_rect(r, width, true));
            banner_dismiss_rect = banner_dismiss_rect.map(|r| mirror_rect(r, width, true));
            empty_retry_rect = empty_retry_rect.map(|r| mirror_rect(r, width, true));
            empty_troubleshoot_rect = empty_troubleshoot_rect.map(|r| mirror_rect(r, width, true));
            empty_settings_rect = empty_settings_rect.map(|r| mirror_rect(r, width, true));
            footer_dot_center = mirror_point(footer_dot_center, width, true);
            footer_title_rect = mirror_rect(footer_title_rect, width, true);
            settings_btn = mirror_rect(settings_btn, width, true);
            refresh_btn = mirror_rect(refresh_btn, width, true);
            link_btn = mirror_rect(link_btn, width, true);
            power_btn = mirror_rect(power_btn, width, true);
            for row in &mut rows {
                row.icon_center = mirror_point(row.icon_center, width, true);
                row.name_rect = mirror_rect(row.name_rect, width, true);
                row.badge_rect = mirror_rect(row.badge_rect, width, true);
                row.power_btn_rect = row.power_btn_rect.map(|r| mirror_rect(r, width, true));
                row.features_toggle_rect = row
                    .features_toggle_rect
                    .map(|r| mirror_rect(r, width, true));
                row.brightness_slider = row.brightness_slider.mirrored(width, true);
                row.value_rect = mirror_rect(row.value_rect, width, true);
                row.contrast_slider = row.contrast_slider.map(|s| s.mirrored(width, true));
                row.contrast_value_rect =
                    row.contrast_value_rect.map(|r| mirror_rect(r, width, true));
                row.contrast_icon_center = row
                    .contrast_icon_center
                    .map(|p| mirror_point(p, width, true));
                row.volume_slider = row.volume_slider.map(|s| s.mirrored(width, true));
                row.volume_value_rect = row.volume_value_rect.map(|r| mirror_rect(r, width, true));
                row.mute_btn_rect = row.mute_btn_rect.map(|r| mirror_rect(r, width, true));
                row.sdr_slider = row.sdr_slider.map(|s| s.mirrored(width, true));
                row.sdr_value_rect = row.sdr_value_rect.map(|r| mirror_rect(r, width, true));
                row.sdr_icon_center = row.sdr_icon_center.map(|p| mirror_point(p, width, true));
                row.inputs_label_rect = row.inputs_label_rect.map(|r| mirror_rect(r, width, true));
                for pill in &mut row.input_pills {
                    pill.rect = mirror_rect(pill.rect, width, true);
                }
            }
        }

        Self {
            width,
            height: total_height,
            compact,
            is_rtl,
            text_scale: ts,
            viewport,
            scroll_y: clamped_scroll,
            max_scroll,
            banner_rect,
            banner_msg_rect,
            banner_retry_rect,
            banner_reenable_rect,
            banner_dismiss_rect,
            rows,
            empty_reason,
            empty_retry_rect,
            empty_troubleshoot_rect,
            empty_settings_rect,
            footer_rect,
            footer_dot_center,
            footer_title_rect,
            power_btn,
            link_btn,
            refresh_btn,
            settings_btn,
        }
    }

    pub fn row_by_id(&self, monitor_id: &str) -> Option<&MonitorRowLayout> {
        self.rows.iter().find(|r| r.monitor_id == monitor_id)
    }

    pub fn hit_test(&self, x: f32, y: f32) -> PanelHit {
        if hit_rect(self.power_btn, x, y) {
            return PanelHit::FooterPowerButton;
        }
        if hit_rect(self.link_btn, x, y) {
            return PanelHit::LinkButton;
        }
        if hit_rect(self.refresh_btn, x, y) {
            return PanelHit::RefreshButton;
        }
        if hit_rect(self.settings_btn, x, y) {
            return PanelHit::SettingsButton;
        }
        if !hit_rect(self.viewport, x, y) {
            return PanelHit::None;
        }
        if let Some(r) = self.banner_retry_rect
            && hit_rect(r, x, y)
        {
            return PanelHit::BannerRetry;
        }
        if let Some(r) = self.banner_reenable_rect
            && hit_rect(r, x, y)
        {
            return PanelHit::BannerReenableDdc;
        }
        if let Some(r) = self.banner_dismiss_rect
            && hit_rect(r, x, y)
        {
            return PanelHit::BannerDismiss;
        }
        if let Some(r) = self.empty_settings_rect
            && hit_rect(r, x, y)
        {
            return PanelHit::EmptyOpenSettings;
        }
        if let Some(r) = self.empty_retry_rect
            && hit_rect(r, x, y)
        {
            return PanelHit::RetryButton;
        }
        if let Some(r) = self.empty_troubleshoot_rect
            && hit_rect(r, x, y)
        {
            return PanelHit::TroubleshootingLink;
        }
        for row in &self.rows {
            if let Some(r) = row.features_toggle_rect
                && hit_rect(r, x, y)
            {
                return PanelHit::FeaturesToggle(row.monitor_id.clone());
            }
            if let Some(r) = row.power_btn_rect
                && hit_rect(r, x, y)
            {
                return PanelHit::PowerButton(row.monitor_id.clone());
            }
            if hit_rect(row.brightness_slider.hit, x, y) {
                return PanelHit::BrightnessSlider(row.monitor_id.clone());
            }
            if let Some(cs) = row.contrast_slider
                && hit_rect(cs.hit, x, y)
            {
                return PanelHit::ContrastSlider(row.monitor_id.clone());
            }
            if let Some(mb) = row.mute_btn_rect
                && hit_rect(mb, x, y)
            {
                return PanelHit::MuteToggle(row.monitor_id.clone());
            }
            if let Some(vs) = row.volume_slider
                && hit_rect(vs.hit, x, y)
            {
                return PanelHit::VolumeSlider(row.monitor_id.clone());
            }
            if let Some(ss) = row.sdr_slider
                && hit_rect(ss.hit, x, y)
            {
                return PanelHit::SdrSlider(row.monitor_id.clone());
            }
            for pill in &row.input_pills {
                if hit_rect(pill.rect, x, y) {
                    return PanelHit::InputButton(row.monitor_id.clone(), pill.code);
                }
            }
        }
        PanelHit::None
    }

    /// Returns ordered visible interactive targets and their DIP rectangles in visual reading order.
    pub fn focus_order(&self) -> Vec<(PanelHit, D2D_RECT_F)> {
        let mut items = Vec::new();
        if let Some(r) = self.banner_retry_rect {
            items.push((PanelHit::BannerRetry, r));
        }
        if let Some(r) = self.banner_reenable_rect {
            items.push((PanelHit::BannerReenableDdc, r));
        }
        if let Some(r) = self.banner_dismiss_rect {
            items.push((PanelHit::BannerDismiss, r));
        }
        for row in &self.rows {
            if let Some(r) = row.power_btn_rect {
                items.push((PanelHit::PowerButton(row.monitor_id.clone()), r));
            }
            if let Some(r) = row.features_toggle_rect {
                items.push((PanelHit::FeaturesToggle(row.monitor_id.clone()), r));
            }
            items.push((
                PanelHit::BrightnessSlider(row.monitor_id.clone()),
                row.brightness_slider.hit,
            ));
            if let Some(cs) = row.contrast_slider {
                items.push((PanelHit::ContrastSlider(row.monitor_id.clone()), cs.hit));
            }
            if let Some(mb) = row.mute_btn_rect {
                items.push((PanelHit::MuteToggle(row.monitor_id.clone()), mb));
            }
            if let Some(vs) = row.volume_slider {
                items.push((PanelHit::VolumeSlider(row.monitor_id.clone()), vs.hit));
            }
            if let Some(ss) = row.sdr_slider {
                items.push((PanelHit::SdrSlider(row.monitor_id.clone()), ss.hit));
            }
            for pill in &row.input_pills {
                items.push((
                    PanelHit::InputButton(row.monitor_id.clone(), pill.code),
                    pill.rect,
                ));
            }
        }
        if let Some(r) = self.empty_settings_rect {
            items.push((PanelHit::EmptyOpenSettings, r));
        }
        if let Some(r) = self.empty_retry_rect {
            items.push((PanelHit::RetryButton, r));
        }
        if let Some(r) = self.empty_troubleshoot_rect {
            items.push((PanelHit::TroubleshootingLink, r));
        }
        items.push((PanelHit::FooterPowerButton, self.power_btn));
        items.push((PanelHit::LinkButton, self.link_btn));
        items.push((PanelHit::RefreshButton, self.refresh_btn));
        items.push((PanelHit::SettingsButton, self.settings_btn));
        items
    }

    pub fn footer_anchor_rect(&self, target: &PanelHit) -> Option<D2D_RECT_F> {
        match target {
            PanelHit::FooterPowerButton => Some(self.power_btn),
            PanelHit::LinkButton => Some(self.link_btn),
            PanelHit::RefreshButton => Some(self.refresh_btn),
            PanelHit::SettingsButton => Some(self.settings_btn),
            _ => None,
        }
    }

    /// Computes the clamped DIP rectangle for a footer button tooltip (5 DIP above anchor).
    pub fn footer_tooltip_rect(&self, target: &PanelHit, text: &str) -> Option<D2D_RECT_F> {
        let anchor = self.footer_anchor_rect(target)?;
        let ts = self.text_scale.clamp(1.0, 2.25);
        let max_w = (self.width - 16.0).max(52.0);
        let w =
            ((text.chars().count() as f32 * 6.2 + 16.0) * ts).clamp((52.0 * ts).min(max_w), max_w);
        let h = (22.0 * ts).round().max(22.0);
        let cx = (anchor.left + anchor.right) * 0.5;
        let left = (cx - w * 0.5).clamp(8.0, (self.width - w - 8.0).max(8.0));
        let top = (anchor.top - h - 5.0).max(4.0);
        Some(rect(left, top, left + w, top + h))
    }

    /// Returns whether `(x, y)` lies inside the active footer tooltip or the 5 DIP vertical bridge
    /// connecting it to its anchor button (horizontally clamped so moving sideways onto an adjacent
    /// footer button switches tooltips immediately).
    pub fn hit_test_footer_tooltip_zone(
        &self,
        target: &PanelHit,
        text: &str,
        x: f32,
        y: f32,
    ) -> bool {
        let Some(anchor) = self.footer_anchor_rect(target) else {
            return false;
        };
        let Some(tip) = self.footer_tooltip_rect(target, text) else {
            return false;
        };
        if hit_rect(tip, x, y) {
            return true;
        }
        let bridge_left = anchor.left.min(tip.left);
        let bridge_right = anchor.right.max(tip.right);
        let bridge = rect(bridge_left, tip.bottom, bridge_right, anchor.top);
        hit_rect(bridge, x, y)
    }
}

pub fn footer_tooltip_text<'a>(target: &PanelHit, strings: &'a PanelStrings) -> Option<&'a str> {
    match target {
        PanelHit::FooterPowerButton => Some(strings.sleep_tooltip.as_ref()),
        PanelHit::LinkButton => Some(strings.link_tooltip.as_ref()),
        PanelHit::RefreshButton => Some(strings.refresh_tooltip.as_ref()),
        PanelHit::SettingsButton => Some(strings.settings_tooltip.as_ref()),
        _ => None,
    }
}

/// Resolves which footer tooltip (if any) should be shown, preferring pointer hover over keyboard
/// focus and respecting Escape dismissal for the active target.
pub fn resolve_active_footer_tooltip<'a>(
    hovered: &PanelHit,
    focused: &PanelHit,
    keyboard_focus_visible: bool,
    dismissed_for: Option<&PanelHit>,
    strings: &'a PanelStrings,
) -> Option<(PanelHit, &'a str)> {
    let candidate = if hovered.is_footer_button() {
        Some(hovered)
    } else if keyboard_focus_visible && focused.is_footer_button() {
        Some(focused)
    } else {
        None
    }?;
    if dismissed_for == Some(candidate) {
        return None;
    }
    let text = footer_tooltip_text(candidate, strings)?;
    Some((candidate.clone(), text))
}

/// Formats the panel footer title including non-color worker status suffixes.
pub fn panel_footer_title(worker_status: WorkerStatus, strings: &PanelStrings) -> String {
    match worker_status {
        WorkerStatus::Mock => format!("{} · {}", strings.title, strings.mock_suffix),
        WorkerStatus::Connecting => format!("{} · {}", strings.title, strings.connecting_suffix),
        WorkerStatus::Disconnected => format!("{} · {}", strings.title, strings.offline_suffix),
        WorkerStatus::Live => strings.title.to_string(),
    }
}

pub fn step_focus_index(len: usize, current: Option<usize>, backward: bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(match (current, backward) {
        (None, false) => 0,
        (None, true) => len - 1,
        (Some(idx), false) => (idx + 1) % len,
        (Some(idx), true) => (idx + len - 1) % len,
    })
}

pub fn clamp_panel_focus(current: &PanelHit, layout: &PanelLayout) -> PanelHit {
    if *current == PanelHit::None {
        return PanelHit::None;
    }
    let order = layout.focus_order();
    if order.iter().any(|(h, _)| h == current) {
        return current.clone();
    }
    order
        .first()
        .map(|(h, _)| h.clone())
        .unwrap_or(PanelHit::None)
}

pub fn clamp_settings_focus(
    current: SettingsHit,
    layout: &SettingsLayout,
    settings: &AppSettings,
) -> SettingsHit {
    if current == SettingsHit::None {
        return SettingsHit::None;
    }
    let current = crate::a11y_tree::canonical_settings_focus_hit(current);
    let order = layout.focus_order(settings);
    if order.iter().any(|(h, _)| *h == current) {
        return current;
    }
    // Try nearest valid neighbor for indexed controls before falling back to active tab.
    match current {
        SettingsHit::LanguageOption(_) => {
            if order
                .iter()
                .any(|(h, _)| *h == SettingsHit::LanguageSelector)
            {
                return SettingsHit::LanguageSelector;
            }
        }
        SettingsHit::ResetSettings => {
            if order
                .iter()
                .any(|(h, _)| *h == SettingsHit::CancelResetSettings)
            {
                return SettingsHit::CancelResetSettings;
            }
            if order
                .iter()
                .any(|(h, _)| *h == SettingsHit::ConfirmResetSettings)
            {
                return SettingsHit::ConfirmResetSettings;
            }
        }
        SettingsHit::ConfirmResetSettings | SettingsHit::CancelResetSettings => {
            if order.iter().any(|(h, _)| *h == SettingsHit::ResetSettings) {
                return SettingsHit::ResetSettings;
            }
        }
        SettingsHit::MonitorDragHandle(i)
        | SettingsHit::MonitorMoveUp(i)
        | SettingsHit::MonitorMoveDown(i)
        | SettingsHit::MonitorRename(i)
        | SettingsHit::MonitorCycleVcp(i)
        | SettingsHit::MonitorMinMinus(i)
        | SettingsHit::MonitorMinPlus(i)
        | SettingsHit::MonitorMaxMinus(i)
        | SettingsHit::MonitorMaxPlus(i)
        | SettingsHit::MonitorToggleHide(i)
        | SettingsHit::MonitorToggleDisableDdc(i)
        | SettingsHit::MonitorToggleHdrSdr(i)
        | SettingsHit::MonitorToggleGamma(i)
        | SettingsHit::MonitorToggleExtendMin(i)
        | SettingsHit::MonitorExtMinBpMinus(i)
        | SettingsHit::MonitorExtMinBpPlus(i)
        | SettingsHit::MonitorCalAdd(i)
        | SettingsHit::MonitorCalInputMinus(i)
        | SettingsHit::MonitorCalInputPlus(i)
        | SettingsHit::MonitorCalOutputMinus(i)
        | SettingsHit::MonitorCalOutputPlus(i)
        | SettingsHit::MonitorCalRemove(i)
        | SettingsHit::MonitorCalReset(i)
        | SettingsHit::MonitorClearQuarantine(i) => {
            if !layout.monitor_cards.is_empty() {
                let clamped = i.min(layout.monitor_cards.len() - 1);
                return SettingsHit::MonitorRename(clamped);
            }
        }
        SettingsHit::TimeRuleTimeMinus(i)
        | SettingsHit::TimeRuleEditTime(i)
        | SettingsHit::TimeRuleTimePlus(i)
        | SettingsHit::TimeRuleBrightMinus(i)
        | SettingsHit::TimeRuleBrightPlus(i)
        | SettingsHit::TimeRuleCycleSun(i)
        | SettingsHit::TimeRuleMonitorsToggle(i)
        | SettingsHit::TimeRuleMonitorMinus(i, _)
        | SettingsHit::TimeRuleMonitorPlus(i, _)
        | SettingsHit::TimeRuleMonitorReset(i, _)
        | SettingsHit::TimeRuleToggle(i)
        | SettingsHit::TimeRuleRemove(i) => {
            if !layout.time_rows.is_empty() {
                let clamped = i.min(layout.time_rows.len() - 1);
                return SettingsHit::TimeRuleTimeMinus(clamped);
            }
            return SettingsHit::TimeRuleAdd;
        }
        SettingsHit::HotkeyBadge(i)
        | SettingsHit::HotkeyToggle(i)
        | SettingsHit::HotkeyCycleAction(i)
        | SettingsHit::HotkeyCycleTarget(i)
        | SettingsHit::HotkeyPresetMinus(i)
        | SettingsHit::HotkeyEditVcp(i)
        | SettingsHit::HotkeyPresetPlus(i)
        | SettingsHit::HotkeyRemove(i) => {
            if !layout.hotkey_rows.is_empty() {
                let clamped = i.min(layout.hotkey_rows.len() - 1);
                return SettingsHit::HotkeyBadge(clamped);
            }
            return SettingsHit::HotkeyAdd;
        }
        _ => {}
    }
    SettingsHit::Tab(layout.active_tab)
}

/// Computes an updated `scroll_y` that brings `target_rect` fully inside `viewport`.
pub fn compute_scroll_for_rect(
    target_rect: D2D_RECT_F,
    viewport: D2D_RECT_F,
    scroll_y: f32,
    max_scroll: f32,
) -> f32 {
    if max_scroll <= 0.0 {
        return 0.0;
    }
    let pad = 6.0;
    let mut next = scroll_y;
    if target_rect.top < viewport.top + pad {
        next -= (viewport.top + pad) - target_rect.top;
    } else if target_rect.bottom > viewport.bottom - pad {
        next += target_rect.bottom - (viewport.bottom - pad);
    }
    next.clamp(0.0, max_scroll)
}

pub fn is_scrollable_settings_hit(tab: SettingsTab, hit: SettingsHit) -> bool {
    if matches!(
        hit,
        SettingsHit::None
            | SettingsHit::Tab(_)
            | SettingsHit::CloseButton
            | SettingsHit::OpenSettingsFile
            | SettingsHit::ResetSettings
            | SettingsHit::ConfirmResetSettings
            | SettingsHit::CancelResetSettings
            | SettingsHit::GenerateReport
            | SettingsHit::HotkeyAdd
            | SettingsHit::HotkeyStepMinus
            | SettingsHit::HotkeyStepPlus
    ) {
        return false;
    }
    let _ = tab;
    true
}

#[derive(Debug, Clone)]
pub struct MonitorCardLayout {
    pub card: D2D_RECT_F,
    pub drag_handle: D2D_RECT_F,
    pub name_rect: D2D_RECT_F,
    pub badge_rect: D2D_RECT_F,
    pub info_rect: D2D_RECT_F,
    pub min_label_rect: D2D_RECT_F,
    pub max_label_rect: D2D_RECT_F,
    pub move_up: D2D_RECT_F,
    pub move_down: D2D_RECT_F,
    pub rename_btn: D2D_RECT_F,
    pub vcp_btn: D2D_RECT_F,
    pub min_minus: D2D_RECT_F,
    pub min_val: D2D_RECT_F,
    pub min_plus: D2D_RECT_F,
    pub max_minus: D2D_RECT_F,
    pub max_val: D2D_RECT_F,
    pub max_plus: D2D_RECT_F,
    pub toggle_hide: D2D_RECT_F,
    pub toggle_disable_ddc: D2D_RECT_F,
    pub toggle_hdr_sdr: D2D_RECT_F,
    pub toggle_gamma: D2D_RECT_F,
    pub toggle_extend_min: D2D_RECT_F,
    pub ext_min_bp_label_rect: D2D_RECT_F,
    pub ext_min_bp_minus: D2D_RECT_F,
    pub ext_min_bp_val: D2D_RECT_F,
    pub ext_min_bp_plus: D2D_RECT_F,
    pub cal_label_rect: D2D_RECT_F,
    pub cal_add_btn: D2D_RECT_F,
    pub cal_in_label_rect: D2D_RECT_F,
    pub cal_in_minus: D2D_RECT_F,
    pub cal_in_val: D2D_RECT_F,
    pub cal_in_plus: D2D_RECT_F,
    pub cal_out_label_rect: D2D_RECT_F,
    pub cal_out_minus: D2D_RECT_F,
    pub cal_out_val: D2D_RECT_F,
    pub cal_out_plus: D2D_RECT_F,
    pub cal_remove_btn: D2D_RECT_F,
    pub cal_reset_btn: D2D_RECT_F,
    pub quarantine_badge_rect: Option<D2D_RECT_F>,
    pub clear_quarantine_btn: Option<D2D_RECT_F>,
}

#[derive(Debug, Clone)]
pub struct TimeRuleMonitorRowLayout {
    pub name_rect: D2D_RECT_F,
    pub minus: D2D_RECT_F,
    pub val: D2D_RECT_F,
    pub plus: D2D_RECT_F,
    pub reset: Option<D2D_RECT_F>,
}

#[derive(Debug, Clone)]
pub struct TimeRuleRowLayout {
    pub row: D2D_RECT_F,
    pub time_minus: D2D_RECT_F,
    pub time_val: D2D_RECT_F,
    pub time_plus: D2D_RECT_F,
    pub bright_minus: D2D_RECT_F,
    pub bright_val: D2D_RECT_F,
    pub bright_plus: D2D_RECT_F,
    pub sun_btn: D2D_RECT_F,
    pub monitors_btn: D2D_RECT_F,
    pub toggle: D2D_RECT_F,
    pub remove_btn: D2D_RECT_F,
    pub monitor_rows: Vec<TimeRuleMonitorRowLayout>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyRegStatus {
    Registered,
    Disabled,
    Unset,
    InvalidAccelerator,
    Duplicate,
    OsConflict,
}

impl HotkeyRegStatus {
    pub fn has_conflict(self) -> bool {
        matches!(
            self,
            Self::InvalidAccelerator | Self::Duplicate | Self::OsConflict
        )
    }

    pub fn warning_text(self) -> Option<&'static str> {
        match self {
            Self::OsConflict => Some("⚠ Conflict: already registered by another app"),
            Self::Duplicate => Some("⚠ Conflict: duplicate shortcut"),
            Self::InvalidAccelerator => Some("⚠ Invalid shortcut"),
            Self::Registered | Self::Disabled | Self::Unset => None,
        }
    }
}

pub const ACTIVE_MONITOR_TARGET: &str = "__active__";

pub fn format_input_source_short(code: u16) -> String {
    match code {
        0x01 => "VGA 1".to_string(),
        0x02 => "VGA 2".to_string(),
        0x03 => "DVI 1".to_string(),
        0x04 => "DVI 2".to_string(),
        0x0F => "DP 1".to_string(),
        0x10 => "DP 2".to_string(),
        0x11 => "HDMI 1".to_string(),
        0x12 => "HDMI 2".to_string(),
        0x13 => "HDMI 3".to_string(),
        0x14 => "HDMI 4".to_string(),
        0x1B => "USB-C".to_string(),
        other => format!("0x{other:02X}"),
    }
}

pub fn hotkey_action_has_target(action: &str) -> bool {
    !matches!(action, "toggle_panel")
}

pub fn hotkey_action_has_preset(action: &str) -> bool {
    matches!(
        action,
        "set_brightness" | "cycle_brightness" | "set_input" | "set_vcp"
    )
}

#[derive(Debug, Clone)]
pub struct HotkeyRowLayout {
    pub row: D2D_RECT_F,
    pub name_rect: D2D_RECT_F,
    pub name_capture_rect: D2D_RECT_F,
    pub cancel_hint_rect: D2D_RECT_F,
    pub conflict_div_y: f32,
    pub conflict_text_rect: D2D_RECT_F,
    pub badge_rect: D2D_RECT_F,
    pub action_btn: D2D_RECT_F,
    pub target_btn: D2D_RECT_F,
    pub preset_minus: D2D_RECT_F,
    pub preset_val: D2D_RECT_F,
    pub preset_plus: D2D_RECT_F,
    pub toggle: D2D_RECT_F,
    pub remove_btn: D2D_RECT_F,
    #[cfg(test)]
    pub has_conflict: bool,
}

#[derive(Debug, Clone)]
pub struct SettingsLayout {
    pub width: f32,
    pub height: f32,
    pub is_rtl: bool,
    pub text_scale: f32,
    pub active_tab: SettingsTab,
    pub sidebar_rect: D2D_RECT_F,
    pub brand_icon_center: D2D_POINT_2F,
    pub brand_text_rect: D2D_RECT_F,
    pub sidebar_viewport: D2D_RECT_F,
    pub sidebar_scroll_y: f32,
    pub sidebar_max_scroll: f32,
    pub tab_rects: [D2D_RECT_F; 7],
    pub content_left: f32,
    pub content_right: f32,
    pub section_title_rect: D2D_RECT_F,
    pub section_divider_y: f32,
    pub viewport: D2D_RECT_F,
    pub scroll_y: f32,
    pub max_scroll: f32,
    pub features_card_h: f32,
    pub sensor_card_h: f32,
    pub updates_card_h: f32,
    pub memory_card_h: f32,
    // General
    pub warning_banner_rect: Option<D2D_RECT_F>,
    pub warning_dismiss_btn: Option<D2D_RECT_F>,
    pub language_btn: D2D_RECT_F,
    pub language_option_rects: Vec<D2D_RECT_F>,
    pub theme_btns: [D2D_RECT_F; 3],
    pub backdrop_btns: [D2D_RECT_F; 3],
    pub overlay_style_btns: [D2D_RECT_F; 2],
    pub toggle_auto_launch: D2D_RECT_F,
    pub toggle_linked: D2D_RECT_F,
    pub toggle_percentage: D2D_RECT_F,
    pub toggle_compact: D2D_RECT_F,
    pub toggle_hide_lid: D2D_RECT_F,
    pub toggle_hardware_rendering: D2D_RECT_F,
    pub toggle_mock: D2D_RECT_F,
    pub toggle_invert_scroll: D2D_RECT_F,
    pub toggle_disable_overlay: D2D_RECT_F,
    pub toggle_apply_brightness_startup: D2D_RECT_F,
    pub toggle_auto_apply_brightness: D2D_RECT_F,
    pub skip_auto_apply_label_rect: Option<D2D_RECT_F>,
    pub skip_auto_apply_btns: Vec<D2D_RECT_F>,
    pub toggle_ac_profile: D2D_RECT_F,
    pub ac_level_label_rect: D2D_RECT_F,
    pub ac_level_minus: D2D_RECT_F,
    pub ac_level_plus: D2D_RECT_F,
    pub toggle_battery_profile: D2D_RECT_F,
    pub battery_level_label_rect: D2D_RECT_F,
    pub battery_level_minus: D2D_RECT_F,
    pub battery_level_plus: D2D_RECT_F,
    pub taskbar_scroll_btns: [D2D_RECT_F; 3],
    pub tray_middle_click_btn: D2D_RECT_F,
    pub scroll_step_label_rect: D2D_RECT_F,
    pub scroll_minus: D2D_RECT_F,
    pub scroll_plus: D2D_RECT_F,
    pub overlay_timeout_label_rect: D2D_RECT_F,
    pub overlay_timeout_minus: D2D_RECT_F,
    pub overlay_timeout_plus: D2D_RECT_F,
    pub taskbar_pos_btn: D2D_RECT_F,
    pub tray_style_btns: [D2D_RECT_F; 2],
    pub sleep_action_btns: [D2D_RECT_F; 2],
    pub open_settings_btn: D2D_RECT_F,
    pub reset_settings_btn: D2D_RECT_F,
    pub reset_confirm_btn: Option<D2D_RECT_F>,
    pub reset_cancel_btn: Option<D2D_RECT_F>,
    pub generate_report_btn: Option<D2D_RECT_F>,
    // Monitors
    pub toggle_sort_by_layout: D2D_RECT_F,
    pub monitors_empty_reason: Option<EmptyDisplayReason>,
    pub monitors_empty_card: Option<D2D_RECT_F>,
    pub monitors_retry_rect: Option<D2D_RECT_F>,
    pub monitors_troubleshoot_rect: Option<D2D_RECT_F>,
    pub monitor_cards: Vec<MonitorCardLayout>,
    // Features
    pub toggle_feat_contrast: D2D_RECT_F,
    pub toggle_feat_volume: D2D_RECT_F,
    pub toggle_feat_input: D2D_RECT_F,
    pub toggle_feat_power: D2D_RECT_F,
    pub toggle_feat_check_current: D2D_RECT_F,
    // Time Adjustments
    pub time_rows: Vec<TimeRuleRowLayout>,
    pub time_add_btn: D2D_RECT_F,
    pub lat_label_rect: D2D_RECT_F,
    pub lat_minus: D2D_RECT_F,
    pub lat_val: D2D_RECT_F,
    pub lat_plus: D2D_RECT_F,
    pub lon_label_rect: D2D_RECT_F,
    pub lon_minus: D2D_RECT_F,
    pub lon_val: D2D_RECT_F,
    pub lon_plus: D2D_RECT_F,
    pub time_options_card: D2D_RECT_F,
    pub time_speed_label_rect: D2D_RECT_F,
    pub time_speed_btn: D2D_RECT_F,
    pub time_animate_label_rect: D2D_RECT_F,
    pub time_animate_hint_rect: D2D_RECT_F,
    pub time_animate_toggle: D2D_RECT_F,
    pub time_startup_label_rect: D2D_RECT_F,
    pub time_startup_toggle: D2D_RECT_F,
    pub time_wake_label_rect: D2D_RECT_F,
    pub time_wake_toggle: D2D_RECT_F,
    pub time_wake_window_label_rect: D2D_RECT_F,
    pub time_wake_window_minus: D2D_RECT_F,
    pub time_wake_window_plus: D2D_RECT_F,
    pub time_wake_window_enabled: bool,
    pub time_priority_label_rect: D2D_RECT_F,
    pub time_priority_hint_rect: D2D_RECT_F,
    pub time_priority_btn: D2D_RECT_F,
    pub time_idle_card: D2D_RECT_F,
    pub time_idle_title_rect: D2D_RECT_F,
    pub time_idle_enable_label_rect: D2D_RECT_F,
    pub time_idle_enable_toggle: D2D_RECT_F,
    pub time_idle_controls_enabled: bool,
    pub time_idle_timeout_label_rect: D2D_RECT_F,
    pub time_idle_timeout_minus: D2D_RECT_F,
    pub time_idle_timeout_plus: D2D_RECT_F,
    pub time_idle_bright_label_rect: D2D_RECT_F,
    pub time_idle_bright_minus: D2D_RECT_F,
    pub time_idle_bright_plus: D2D_RECT_F,
    pub time_idle_fs_label_rect: D2D_RECT_F,
    pub time_idle_fs_toggle: D2D_RECT_F,
    pub time_idle_media_label_rect: D2D_RECT_F,
    pub time_idle_media_toggle: D2D_RECT_F,
    pub time_pause_fs_label_rect: D2D_RECT_F,
    pub time_pause_fs_toggle: D2D_RECT_F,
    // Hotkeys
    pub toggle_hotkeys_break_linked: D2D_RECT_F,
    pub hotkey_rows: Vec<HotkeyRowLayout>,
    pub hotkey_add_btn: D2D_RECT_F,
    pub hotkey_step_label_rect: D2D_RECT_F,
    pub hotkey_step_minus: D2D_RECT_F,
    pub hotkey_step_plus: D2D_RECT_F,
    // Light Sensor
    pub toggle_light_sensor: D2D_RECT_F,
    pub sensor_source_btns: [D2D_RECT_F; 2],
    pub sensor_min_lux_label_rect: D2D_RECT_F,
    pub sensor_min_lux_minus: D2D_RECT_F,
    pub sensor_min_lux_plus: D2D_RECT_F,
    pub sensor_max_lux_label_rect: D2D_RECT_F,
    pub sensor_max_lux_minus: D2D_RECT_F,
    pub sensor_max_lux_plus: D2D_RECT_F,
    pub sensor_min_bright_label_rect: D2D_RECT_F,
    pub sensor_min_bright_minus: D2D_RECT_F,
    pub sensor_min_bright_plus: D2D_RECT_F,
    pub sensor_max_bright_label_rect: D2D_RECT_F,
    pub sensor_max_bright_minus: D2D_RECT_F,
    pub sensor_max_bright_plus: D2D_RECT_F,
    // About / Updater
    pub about_card_rect: D2D_RECT_F,
    pub about_github_link: D2D_RECT_F,
    pub about_troubleshoot_link: D2D_RECT_F,
    pub about_show_intro_btn: D2D_RECT_F,
    pub update_btn: D2D_RECT_F,
    pub close_btn: D2D_RECT_F,
}

#[inline]
fn shift_rect_y(r: &mut D2D_RECT_F, dy: f32) {
    r.top += dy;
    r.bottom += dy;
}

impl SettingsLayout {
    #[allow(clippy::too_many_arguments)]
    pub fn compute(
        width: f32,
        height: f32,
        active_tab: SettingsTab,
        monitors_len: usize,
        rules_len: usize,
        hotkeys_len: usize,
        hotkey_conflicts: &[bool],
        scroll_y: f32,
        reset_confirm_pending: bool,
        has_warning_banner: bool,
    ) -> Self {
        Self::compute_with_options(
            width,
            height,
            active_tab,
            monitors_len,
            rules_len,
            hotkeys_len,
            hotkey_conflicts,
            scroll_y,
            reset_confirm_pending,
            has_warning_banner,
            1.0,
            false,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compute_with_options(
        width: f32,
        height: f32,
        active_tab: SettingsTab,
        monitors_len: usize,
        rules_len: usize,
        hotkeys_len: usize,
        hotkey_conflicts: &[bool],
        scroll_y: f32,
        reset_confirm_pending: bool,
        has_warning_banner: bool,
        text_scale: f32,
        is_rtl: bool,
        language_dropdown_open: bool,
    ) -> Self {
        let monitors_empty_reason = if monitors_len == 0 {
            Some(EmptyDisplayReason::NoDisplays)
        } else {
            None
        };
        Self::compute_with_empty_reason(
            width,
            height,
            active_tab,
            monitors_len,
            monitors_empty_reason,
            rules_len,
            hotkeys_len,
            hotkey_conflicts,
            scroll_y,
            reset_confirm_pending,
            has_warning_banner,
            text_scale,
            is_rtl,
            language_dropdown_open,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compute_with_empty_reason(
        width: f32,
        height: f32,
        active_tab: SettingsTab,
        monitors_len: usize,
        monitors_empty_reason: Option<EmptyDisplayReason>,
        rules_len: usize,
        hotkeys_len: usize,
        hotkey_conflicts: &[bool],
        scroll_y: f32,
        reset_confirm_pending: bool,
        has_warning_banner: bool,
        text_scale: f32,
        is_rtl: bool,
        language_dropdown_open: bool,
    ) -> Self {
        Self::compute_with_sidebar_scroll(
            width,
            height,
            active_tab,
            monitors_len,
            monitors_empty_reason,
            rules_len,
            hotkeys_len,
            hotkey_conflicts,
            scroll_y,
            0.0,
            reset_confirm_pending,
            has_warning_banner,
            text_scale,
            is_rtl,
            language_dropdown_open,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compute_with_sidebar_scroll(
        width: f32,
        height: f32,
        active_tab: SettingsTab,
        monitors_len: usize,
        monitors_empty_reason: Option<EmptyDisplayReason>,
        rules_len: usize,
        hotkeys_len: usize,
        hotkey_conflicts: &[bool],
        scroll_y: f32,
        sidebar_scroll_y: f32,
        reset_confirm_pending: bool,
        has_warning_banner: bool,
        text_scale: f32,
        is_rtl: bool,
        language_dropdown_open: bool,
    ) -> Self {
        Self::compute_with_expanded_rules(
            width,
            height,
            active_tab,
            monitors_len,
            monitors_empty_reason,
            rules_len,
            &[],
            hotkeys_len,
            hotkey_conflicts,
            scroll_y,
            sidebar_scroll_y,
            reset_confirm_pending,
            has_warning_banner,
            text_scale,
            is_rtl,
            language_dropdown_open,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compute_with_expanded_rules(
        width: f32,
        height: f32,
        active_tab: SettingsTab,
        monitors_len: usize,
        monitors_empty_reason: Option<EmptyDisplayReason>,
        rules_len: usize,
        expanded_time_rules: &[bool],
        hotkeys_len: usize,
        hotkey_conflicts: &[bool],
        scroll_y: f32,
        sidebar_scroll_y: f32,
        reset_confirm_pending: bool,
        has_warning_banner: bool,
        text_scale: f32,
        is_rtl: bool,
        language_dropdown_open: bool,
    ) -> Self {
        Self::compute_with_monitor_flags(
            width,
            height,
            active_tab,
            monitors_len,
            monitors_empty_reason,
            &[],
            rules_len,
            expanded_time_rules,
            hotkeys_len,
            hotkey_conflicts,
            scroll_y,
            sidebar_scroll_y,
            reset_confirm_pending,
            has_warning_banner,
            text_scale,
            is_rtl,
            language_dropdown_open,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compute_with_monitor_flags(
        width: f32,
        height: f32,
        active_tab: SettingsTab,
        monitors_len: usize,
        monitors_empty_reason: Option<EmptyDisplayReason>,
        monitors_quarantined: &[bool],
        rules_len: usize,
        expanded_time_rules: &[bool],
        hotkeys_len: usize,
        hotkey_conflicts: &[bool],
        scroll_y: f32,
        sidebar_scroll_y: f32,
        reset_confirm_pending: bool,
        has_warning_banner: bool,
        text_scale: f32,
        is_rtl: bool,
        language_dropdown_open: bool,
    ) -> Self {
        Self::compute_with_time_flags(
            width,
            height,
            active_tab,
            monitors_len,
            monitors_empty_reason,
            monitors_quarantined,
            rules_len,
            expanded_time_rules,
            &[],
            true,
            true,
            hotkeys_len,
            hotkey_conflicts,
            scroll_y,
            sidebar_scroll_y,
            reset_confirm_pending,
            has_warning_banner,
            text_scale,
            is_rtl,
            language_dropdown_open,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compute_with_time_flags(
        width: f32,
        height: f32,
        active_tab: SettingsTab,
        monitors_len: usize,
        monitors_empty_reason: Option<EmptyDisplayReason>,
        monitors_quarantined: &[bool],
        rules_len: usize,
        expanded_time_rules: &[bool],
        time_rule_monitor_overrides: &[bool],
        time_wake_window_enabled: bool,
        time_idle_controls_enabled: bool,
        hotkeys_len: usize,
        hotkey_conflicts: &[bool],
        scroll_y: f32,
        sidebar_scroll_y: f32,
        reset_confirm_pending: bool,
        has_warning_banner: bool,
        text_scale: f32,
        is_rtl: bool,
        language_dropdown_open: bool,
    ) -> Self {
        let ts = text_scale.clamp(1.0, 2.25);
        let row_scale = 1.0 + (ts - 1.0) * 0.45;
        let ctrl_h = scaled_control_height(ts);
        let sb_w = (SETTINGS_SIDEBAR_WIDTH_DIP * (1.0 + (ts - 1.0) * 0.25))
            .min(240.0)
            .min((width * 0.34).max(140.0));
        let mut sidebar_rect = rect(0.0, 0.0, sb_w, height);
        let (brand_top, brand_h, sb_vp_top) = if ts <= 1.001 {
            (18.0, 26.0, 56.0)
        } else {
            let bh = (26.0 * ts).ceil();
            let bt = 14.0;
            (bt, bh, (bt + bh + 12.0).max(56.0))
        };
        let mut brand_icon_center = D2D_POINT_2F {
            x: sidebar_rect.left + 26.0,
            y: brand_top + brand_h * 0.5,
        };
        let mut brand_text_rect = rect(
            sidebar_rect.left + 40.0,
            brand_top,
            sidebar_rect.right - 12.0,
            brand_top + brand_h,
        );
        let mut sidebar_viewport = rect(0.0, sb_vp_top, sb_w, (height - 8.0).max(sb_vp_top + 24.0));
        let sb_vp_h = (sidebar_viewport.bottom - sidebar_viewport.top).max(1.0);
        let tab_h = (32.0 * row_scale).round().max(ctrl_h);
        let tab_step = (38.0 * row_scale).round().max(tab_h + 4.0);
        let total_tabs_h = 6.0 + 6.0 * tab_step + tab_h + 6.0;
        let sidebar_max_scroll = (total_tabs_h - sb_vp_h).max(0.0);
        let clamped_sidebar_scroll = sidebar_scroll_y.clamp(0.0, sidebar_max_scroll);
        let mut tab_rects = [rect(0.0, 0.0, 0.0, 0.0); 7];
        for (i, r) in tab_rects.iter_mut().enumerate() {
            let top = sidebar_viewport.top + 6.0 + i as f32 * tab_step - clamped_sidebar_scroll;
            *r = rect(10.0, top, sb_w - 10.0, top + tab_h);
        }

        let mut content_left = sb_w + 26.0;
        let mut content_right = (width - 26.0).max(content_left + 120.0);
        let content_w = (content_right - content_left).max(120.0);
        let (sec_title_top, sec_title_h, section_divider_y, vp_top) = if ts <= 1.001 {
            (20.0, 32.0, 58.0, 62.0)
        } else {
            let th = (32.0 * ts).ceil();
            let tt = 14.0;
            let div_y = tt + th + 6.0;
            (tt, th, div_y, div_y + 4.0)
        };
        let mut section_title_rect = rect(
            content_left,
            sec_title_top,
            content_right,
            sec_title_top + sec_title_h,
        );
        let toggle_w = TOGGLE_WIDTH_DIP;
        let toggle_h = TOGGLE_HEIGHT_DIP;
        let toggle_left = content_right - toggle_w;
        let seg_h = if ts <= 1.001 {
            MIN_TARGET_SIZE_DIP
        } else {
            (MIN_TARGET_SIZE_DIP * row_scale).round().max(ctrl_h)
        };
        let footer_btn_h = if ts <= 1.001 {
            30.0
        } else {
            (30.0 * (1.0 + (ts - 1.0) * 0.2)).round().max(ctrl_h)
        };

        // Compute pinned footer layouts first (anchored to bottom of window) so viewport.bottom
        // never overlaps wrapped footer rows at narrow widths or high text scaling.
        let close_w = (82.0 * (1.0 + (ts - 1.0) * 0.15))
            .round()
            .min(content_w)
            .max(64.0);
        let mut open_settings_btn;
        let mut reset_settings_btn;
        let mut reset_confirm_btn;
        let mut reset_cancel_btn;
        let mut generate_report_btn;
        let mut hotkey_add_btn;
        let mut hotkey_step_label_rect;
        let mut hotkey_step_minus;
        let mut hotkey_step_plus;
        let mut close_btn;

        let general_footer_h = {
            let mut flow = FlowRow::new(content_left, content_right, 0.0, 6.0, 6.0);
            let open_w = (132.0 * (1.0 + (ts - 1.0) * 0.15))
                .round()
                .min(content_w)
                .max(88.0);
            let reset_w = (112.0 * (1.0 + (ts - 1.0) * 0.15))
                .round()
                .min(content_w)
                .max(80.0);
            let cancel_w = (66.0 * (1.0 + (ts - 1.0) * 0.15))
                .round()
                .min(content_w)
                .max(56.0);
            let report_w = (126.0 * (1.0 + (ts - 1.0) * 0.15))
                .round()
                .min(content_w)
                .max(88.0);
            open_settings_btn = flow.place(open_w, footer_btn_h);
            if reset_confirm_pending {
                let confirm = flow.place(reset_w, footer_btn_h);
                let cancel = flow.place(cancel_w, footer_btn_h);
                reset_settings_btn = confirm;
                reset_confirm_btn = Some(confirm);
                reset_cancel_btn = Some(cancel);
                generate_report_btn = None;
            } else {
                reset_settings_btn = flow.place(reset_w, footer_btn_h);
                reset_confirm_btn = None;
                reset_cancel_btn = None;
                generate_report_btn = Some(flow.place(report_w, footer_btn_h));
            }
            let close_placed = flow.place(close_w, footer_btn_h);
            // Right-align close_btn on its row without overlapping preceding buttons.
            let close_top = close_placed.top;
            close_btn = rect(
                (content_right - close_w).max(close_placed.left),
                close_top,
                content_right,
                close_top + footer_btn_h,
            );
            flow.bottom() + 14.0
        };

        let hotkeys_footer_h = {
            let mut flow = FlowRow::new(content_left, content_right, 0.0, 8.0, 6.0);
            let add_w = (116.0 * (1.0 + (ts - 1.0) * 0.15))
                .round()
                .min(content_w)
                .max(84.0);
            hotkey_add_btn = flow.place(add_w, footer_btn_h);
            let step_lbl_w = (68.0 * (1.0 + (ts - 1.0) * 0.15)).round();
            let step_val_w = (38.0 * (1.0 + (ts - 1.0) * 0.15)).round();
            let step_rects = flow.place_group(
                &[
                    step_lbl_w,
                    MIN_TARGET_SIZE_DIP,
                    step_val_w,
                    MIN_TARGET_SIZE_DIP,
                ],
                FlowGroupSpec {
                    inner_gap: 4.0,
                    height: ctrl_h,
                },
            );
            let step_y_off = ((footer_btn_h - ctrl_h) * 0.5).max(0.0);
            hotkey_step_label_rect = rect(
                step_rects[0].left,
                step_rects[0].top + step_y_off,
                step_rects[0].right,
                step_rects[0].bottom + step_y_off,
            );
            hotkey_step_minus = rect(
                step_rects[1].left,
                step_rects[1].top + step_y_off,
                step_rects[1].right,
                step_rects[1].bottom + step_y_off,
            );
            hotkey_step_plus = rect(
                step_rects[3].left,
                step_rects[3].top + step_y_off,
                step_rects[3].right,
                step_rects[3].bottom + step_y_off,
            );
            let hk_close = flow.place(close_w, footer_btn_h);
            let hk_h = flow.bottom() + 14.0;
            if active_tab == SettingsTab::Hotkeys {
                let close_top = hk_close.top;
                close_btn = rect(
                    (content_right - close_w).max(hk_close.left),
                    close_top,
                    content_right,
                    close_top + footer_btn_h,
                );
            }
            hk_h
        };

        let active_footer_h = match active_tab {
            SettingsTab::General => general_footer_h.max(52.0),
            SettingsTab::Hotkeys => hotkeys_footer_h.max(52.0),
            _ => (footer_btn_h + 22.0).max(52.0),
        };
        let footer_top_general = height - general_footer_h.max(44.0);
        shift_rect_y(&mut open_settings_btn, footer_top_general);
        shift_rect_y(&mut reset_settings_btn, footer_top_general);
        if let Some(r) = &mut reset_confirm_btn {
            shift_rect_y(r, footer_top_general);
        }
        if let Some(r) = &mut reset_cancel_btn {
            shift_rect_y(r, footer_top_general);
        }
        if let Some(r) = &mut generate_report_btn {
            shift_rect_y(r, footer_top_general);
        }
        let footer_top_hotkeys = height - hotkeys_footer_h.max(44.0);
        shift_rect_y(&mut hotkey_add_btn, footer_top_hotkeys);
        shift_rect_y(&mut hotkey_step_label_rect, footer_top_hotkeys);
        shift_rect_y(&mut hotkey_step_minus, footer_top_hotkeys);
        shift_rect_y(&mut hotkey_step_plus, footer_top_hotkeys);
        match active_tab {
            SettingsTab::General => shift_rect_y(&mut close_btn, footer_top_general),
            SettingsTab::Hotkeys => shift_rect_y(&mut close_btn, footer_top_hotkeys),
            _ => {
                close_btn = rect(
                    content_right - close_w,
                    height - footer_btn_h - 14.0,
                    content_right,
                    height - 14.0,
                );
            }
        }

        let make_segs3 = |y: f32| {
            let max_seg_w = ((content_w - 84.0) / 3.0).floor().max(MIN_TARGET_SIZE_DIP);
            let seg_w = (64.0 * (1.0 + (ts - 1.0) * 0.25))
                .round()
                .min(max_seg_w)
                .max(MIN_TARGET_SIZE_DIP);
            let seg_gap = 4.0;
            let left = (content_right - (seg_w * 3.0 + seg_gap * 2.0)).max(content_left);
            [
                rect(left, y, left + seg_w, y + seg_h),
                rect(
                    left + seg_w + seg_gap,
                    y,
                    left + seg_w * 2.0 + seg_gap,
                    y + seg_h,
                ),
                rect(
                    left + (seg_w + seg_gap) * 2.0,
                    y,
                    left + seg_w * 3.0 + seg_gap * 2.0,
                    y + seg_h,
                ),
            ]
        };

        let make_segs2 = |y: f32| {
            let max_seg_w = ((content_w - 84.0) / 2.0).floor().max(MIN_TARGET_SIZE_DIP);
            let seg_w = (82.0 * (1.0 + (ts - 1.0) * 0.25))
                .round()
                .min(max_seg_w)
                .max(MIN_TARGET_SIZE_DIP);
            let seg_gap = 4.0;
            let left = (content_right - (seg_w * 2.0 + seg_gap)).max(content_left);
            [
                rect(left, y, left + seg_w, y + seg_h),
                rect(
                    left + seg_w + seg_gap,
                    y,
                    left + seg_w * 2.0 + seg_gap,
                    y + seg_h,
                ),
            ]
        };

        // Viewport for scrollable content on ALL tabs (keeps footer anchored cleanly below)
        let mut viewport = rect(
            content_left - 2.0,
            vp_top,
            content_right + 2.0,
            (height - active_footer_h).max(vp_top + 60.0),
        );
        let vp_h = (viewport.bottom - viewport.top).max(1.0);

        // Compute General tab layout relative to y = 0.0 to get exact height
        let lang_opt_count = if language_dropdown_open {
            tt_i18n::LANGUAGES.len() + 1
        } else {
            0
        };
        let lang_opt_h = (26.0 * row_scale).round().max(MIN_TARGET_SIZE_DIP);
        let seg_step = (26.0 * row_scale).round().max(seg_h + 2.0);
        let tog_step = (26.0 * row_scale).round().max(toggle_h + 2.0);

        let mut gy = 4.0_f32;
        let (mut warning_banner_rect, mut warning_dismiss_btn) = if has_warning_banner {
            let bh = (30.0 * row_scale).round().max(MIN_TARGET_SIZE_DIP + 6.0);
            let br = rect(content_left, gy, content_right, gy + bh);
            let dismiss_w = 62.0_f32.min(content_w * 0.4).max(MIN_TARGET_SIZE_DIP);
            let dismiss = rect(
                br.right - dismiss_w - 6.0,
                br.top + 3.0,
                br.right - 6.0,
                br.top + 3.0 + MIN_TARGET_SIZE_DIP,
            );
            gy += bh + 6.0;
            (Some(br), Some(dismiss))
        } else {
            (None, None)
        };

        let lang_btn_w = (176.0 * (1.0 + (ts - 1.0) * 0.25))
            .round()
            .min((content_w - 80.0).max(80.0));
        let mut language_btn = rect(content_right - lang_btn_w, gy, content_right, gy + seg_h);
        gy += seg_step;

        let mut language_option_rects = Vec::with_capacity(lang_opt_count);
        if language_dropdown_open {
            gy += 2.0;
            for _ in 0..lang_opt_count {
                language_option_rects.push(rect(
                    content_left + 12.0,
                    gy,
                    content_right,
                    gy + lang_opt_h - 2.0,
                ));
                gy += lang_opt_h;
            }
            gy += 6.0;
        }

        let mut theme_btns = make_segs3(gy);
        gy += seg_step;
        let mut backdrop_btns = make_segs3(gy);
        gy += seg_step;
        let mut overlay_style_btns = make_segs2(gy);
        gy += seg_step;
        let mut tray_style_btns = make_segs2(gy);
        gy += seg_step;
        let mut sleep_action_btns = make_segs2(gy);
        gy += seg_step;
        let taskbar_w = (118.0 * (1.0 + (ts - 1.0) * 0.2))
            .round()
            .min((content_w - 80.0).max(80.0));
        let mut taskbar_pos_btn = rect(content_right - taskbar_w, gy, content_right, gy + seg_h);
        gy += seg_step;
        let mut taskbar_scroll_btns = make_segs3(gy);
        gy += seg_step;
        let middle_w = (128.0 * (1.0 + (ts - 1.0) * 0.2))
            .round()
            .min((content_w - 80.0).max(80.0));
        let mut tray_middle_click_btn =
            rect(content_right - middle_w, gy, content_right, gy + seg_h);
        gy += seg_step + 4.0;

        let mut toggle_auto_launch = rect(toggle_left, gy, content_right, gy + toggle_h);
        gy += tog_step;
        let mut toggle_linked = rect(toggle_left, gy, content_right, gy + toggle_h);
        gy += tog_step;
        let mut toggle_percentage = rect(toggle_left, gy, content_right, gy + toggle_h);
        gy += tog_step;
        let mut toggle_compact = rect(toggle_left, gy, content_right, gy + toggle_h);
        gy += tog_step;
        let mut toggle_hide_lid = rect(toggle_left, gy, content_right, gy + toggle_h);
        gy += tog_step;
        let mut toggle_hardware_rendering = rect(toggle_left, gy, content_right, gy + toggle_h);
        gy += tog_step;
        let mut toggle_mock = rect(toggle_left, gy, content_right, gy + toggle_h);
        gy += tog_step;
        let mut toggle_invert_scroll = rect(toggle_left, gy, content_right, gy + toggle_h);
        gy += tog_step;
        let mut toggle_disable_overlay = rect(toggle_left, gy, content_right, gy + toggle_h);
        gy += tog_step;
        let mut toggle_apply_brightness_startup =
            rect(toggle_left, gy, content_right, gy + toggle_h);
        gy += tog_step;
        let mut toggle_auto_apply_brightness = rect(toggle_left, gy, content_right, gy + toggle_h);
        gy += tog_step;
        let (mut skip_auto_apply_label_rect, mut skip_auto_apply_btns) = if monitors_len > 0 {
            let lbl_h = (20.0 * row_scale).round();
            let lbl_r = rect(content_left, gy, content_right, gy + lbl_h);
            let mut skip_flow =
                FlowRow::new(content_left, content_right, lbl_r.bottom + 4.0, 6.0, 6.0);
            let pill_w = (104.0 * (1.0 + (ts - 1.0) * 0.15)).round().min(content_w);
            let mut btns = Vec::with_capacity(monitors_len);
            for _ in 0..monitors_len {
                btns.push(skip_flow.place(pill_w, ctrl_h));
            }
            gy = skip_flow.bottom() + 8.0;
            (Some(lbl_r), btns)
        } else {
            (None, Vec::new())
        };
        let mut toggle_ac_profile = rect(toggle_left, gy, content_right, gy + toggle_h);
        gy += tog_step;
        let p_val_w = (44.0 * (1.0 + (ts - 1.0) * 0.25)).round();
        let mut ac_level_plus = rect(
            content_right - MIN_TARGET_SIZE_DIP,
            gy,
            content_right,
            gy + ctrl_h,
        );
        let mut ac_level_minus = rect(
            (ac_level_plus.left - p_val_w - MIN_TARGET_SIZE_DIP).max(content_left + 80.0),
            gy,
            (ac_level_plus.left - p_val_w).max(content_left + 80.0 + MIN_TARGET_SIZE_DIP),
            gy + ctrl_h,
        );
        let mut ac_level_label_rect = rect(
            content_left,
            gy,
            (ac_level_minus.left - 6.0).max(content_left + 20.0),
            gy + ctrl_h,
        );
        gy += ctrl_h + 6.0;
        let mut toggle_battery_profile = rect(toggle_left, gy, content_right, gy + toggle_h);
        gy += tog_step;
        let mut battery_level_plus = rect(
            content_right - MIN_TARGET_SIZE_DIP,
            gy,
            content_right,
            gy + ctrl_h,
        );
        let mut battery_level_minus = rect(
            (battery_level_plus.left - p_val_w - MIN_TARGET_SIZE_DIP).max(content_left + 80.0),
            gy,
            (battery_level_plus.left - p_val_w).max(content_left + 80.0 + MIN_TARGET_SIZE_DIP),
            gy + ctrl_h,
        );
        let mut battery_level_label_rect = rect(
            content_left,
            gy,
            (battery_level_minus.left - 6.0).max(content_left + 20.0),
            gy + ctrl_h,
        );
        gy += ctrl_h + 8.0;

        let step_h = ctrl_h;
        let (
            mut scroll_step_label_rect,
            mut scroll_minus,
            mut scroll_plus,
            mut overlay_timeout_label_rect,
            mut overlay_timeout_minus,
            mut overlay_timeout_plus,
        ) = if content_w >= 430.0 && ts <= 1.25 {
            let sm = rect(content_left + 114.0, gy, content_left + 138.0, gy + step_h);
            let sp = rect(sm.right + 30.0, gy, sm.right + 54.0, gy + step_h);
            let sl = rect(content_left, gy, sm.left - 6.0, gy + step_h);
            let op = rect(content_right - 24.0, gy, content_right, gy + step_h);
            let om = rect(op.left - 70.0, gy, op.left - 46.0, gy + step_h);
            let ol = rect(sp.right + 16.0, gy, om.left - 6.0, gy + step_h);
            gy += step_h + 12.0;
            (sl, sm, sp, ol, om, op)
        } else {
            // Stack scroll step and overlay timeout onto separate rows for narrow / scaled viewports
            let sp = rect(content_right - 24.0, gy, content_right, gy + step_h);
            let val_w = (36.0 * (1.0 + (ts - 1.0) * 0.25)).round();
            let sm = rect(
                (sp.left - val_w - 24.0).max(content_left + 80.0),
                gy,
                (sp.left - val_w).max(content_left + 104.0),
                gy + step_h,
            );
            let sl = rect(
                content_left,
                gy,
                (sm.left - 6.0).max(content_left + 20.0),
                gy + step_h,
            );
            gy += step_h + 8.0;
            let op = rect(content_right - 24.0, gy, content_right, gy + step_h);
            let ov_val_w = (46.0 * (1.0 + (ts - 1.0) * 0.25)).round();
            let om = rect(
                (op.left - ov_val_w - 24.0).max(content_left + 80.0),
                gy,
                (op.left - ov_val_w).max(content_left + 104.0),
                gy + step_h,
            );
            let ol = rect(
                content_left,
                gy,
                (om.left - 6.0).max(content_left + 20.0),
                gy + step_h,
            );
            gy += step_h + 12.0;
            (sl, sm, sp, ol, om, op)
        };
        let total_general_h = gy;

        // Monitors tab layout (relative to y = 0.0, then shifted by scroll)
        let card_gap = 10.0;
        let monitors_empty_card_h = match monitors_empty_reason {
            Some(EmptyDisplayReason::NoDisplays) => (104.0 * row_scale).round(),
            Some(EmptyDisplayReason::NoCompatibleDisplays) => (144.0 * row_scale).round(),
            _ => 0.0,
        };
        let mut my = 4.0_f32;
        let mut toggle_sort_by_layout = rect(toggle_left, my, content_right, my + toggle_h);
        my += tog_step + 6.0;
        let mut monitors_empty_card = None;
        let mut monitors_retry_rect = None;
        let mut monitors_troubleshoot_rect = None;
        if let Some(reason) = monitors_empty_reason {
            let btn_h = (28.0 * (1.0 + (ts - 1.0) * 0.2))
                .round()
                .max(MIN_TARGET_SIZE_DIP);
            let inner_l = content_left + 14.0;
            let inner_r = content_right - 14.0;
            let mut empty_flow = FlowRow::new(
                inner_l,
                inner_r,
                my + monitors_empty_card_h - btn_h - 12.0,
                12.0,
                6.0,
            );
            let retry_w = (88.0 * (1.0 + (ts - 1.0) * 0.2))
                .round()
                .min(inner_r - inner_l);
            let retry_r = empty_flow.place(retry_w, btn_h);
            let trouble_r = if reason == EmptyDisplayReason::NoCompatibleDisplays {
                let link_w = (210.0 * (1.0 + (ts - 1.0) * 0.25))
                    .round()
                    .min(inner_r - inner_l);
                Some(empty_flow.place(link_w, btn_h))
            } else {
                None
            };
            let card_bot = (my + monitors_empty_card_h).max(empty_flow.bottom() + 12.0);
            let c_rect = rect(content_left, my, content_right, card_bot);
            monitors_empty_card = Some(c_rect);
            monitors_retry_rect = Some(retry_r);
            monitors_troubleshoot_rect = trouble_r;
            my = c_rect.bottom + card_gap;
        }

        let mut monitor_cards = Vec::with_capacity(monitors_len);
        for _ in 0..monitors_len {
            let inner_l = content_left + 12.0;
            let inner_r = content_right - 12.0;
            let inner_w = (inner_r - inner_l).max(80.0);
            let card_top = my;
            let hdr_y = card_top + 8.0;
            let drag_handle = rect(inner_l, hdr_y, inner_l + 18.0, hdr_y + MIN_TARGET_SIZE_DIP);
            let name_start_x = drag_handle.right + 4.0;
            let badge_w = (96.0 * (1.0 + (ts - 1.0) * 0.15))
                .round()
                .min(inner_w * 0.45);
            let rename_w = (56.0 * (1.0 + (ts - 1.0) * 0.15)).round().max(48.0);
            let actions_total_w =
                rename_w + 6.0 + MIN_TARGET_SIZE_DIP + 4.0 + MIN_TARGET_SIZE_DIP + 10.0 + badge_w;
            let (name_rect, rename_btn, move_up, move_down, badge_rect, after_hdr_y) =
                if (inner_r - name_start_x) - actions_total_w >= 80.0 {
                    let badge_r = rect(
                        inner_r - badge_w,
                        hdr_y + 3.0,
                        inner_r,
                        hdr_y + 3.0 + (18.0 * row_scale).round(),
                    );
                    let md = rect(
                        badge_r.left - 10.0 - MIN_TARGET_SIZE_DIP,
                        hdr_y,
                        badge_r.left - 10.0,
                        hdr_y + MIN_TARGET_SIZE_DIP,
                    );
                    let mu = rect(
                        md.left - 4.0 - MIN_TARGET_SIZE_DIP,
                        hdr_y,
                        md.left - 4.0,
                        hdr_y + MIN_TARGET_SIZE_DIP,
                    );
                    let rn = rect(
                        mu.left - 6.0 - rename_w,
                        hdr_y,
                        mu.left - 6.0,
                        hdr_y + MIN_TARGET_SIZE_DIP,
                    );
                    let nr = rect(
                        name_start_x,
                        hdr_y,
                        (rn.left - 8.0).max(name_start_x + 40.0),
                        hdr_y + (24.0 * row_scale).round(),
                    );
                    (
                        nr,
                        rn,
                        mu,
                        md,
                        badge_r,
                        nr.bottom.max(hdr_y + MIN_TARGET_SIZE_DIP) + 4.0,
                    )
                } else {
                    let name_h = (24.0 * row_scale).round();
                    let nr = rect(name_start_x, hdr_y, inner_r - 2.0, hdr_y + name_h);
                    let mut hflow = FlowRow::new(inner_l, inner_r, nr.bottom + 4.0, 6.0, 6.0);
                    let rn = hflow.place(rename_w.min(inner_w), MIN_TARGET_SIZE_DIP);
                    let mu = hflow.place(MIN_TARGET_SIZE_DIP, MIN_TARGET_SIZE_DIP);
                    let md = hflow.place(MIN_TARGET_SIZE_DIP, MIN_TARGET_SIZE_DIP);
                    let badge_r = hflow.place(badge_w.min(inner_w), (20.0 * row_scale).round());
                    (nr, rn, mu, md, badge_r, hflow.bottom() + 4.0)
                };

            let info_h = (20.0 * row_scale).round();
            let info_rect = rect(
                inner_l + 2.0,
                after_hdr_y,
                inner_r - 2.0,
                after_hdr_y + info_h,
            );

            let mut step_flow = FlowRow::new(inner_l, inner_r, info_rect.bottom + 6.0, 10.0, 6.0);
            let min_lbl_w = (44.0 * (1.0 + (ts - 1.0) * 0.2)).round();
            let max_lbl_w = (44.0 * (1.0 + (ts - 1.0) * 0.2)).round();
            let val_w = (44.0 * (1.0 + (ts - 1.0) * 0.2)).round();
            let min_grp = step_flow.place_group(
                &[min_lbl_w, MIN_TARGET_SIZE_DIP, val_w, MIN_TARGET_SIZE_DIP],
                FlowGroupSpec {
                    inner_gap: 2.0,
                    height: ctrl_h,
                },
            );
            let max_grp = step_flow.place_group(
                &[max_lbl_w, MIN_TARGET_SIZE_DIP, val_w, MIN_TARGET_SIZE_DIP],
                FlowGroupSpec {
                    inner_gap: 2.0,
                    height: ctrl_h,
                },
            );
            let vcp_w = (86.0 * (1.0 + (ts - 1.0) * 0.15)).round().min(inner_w);
            let vcp_btn = step_flow.place(vcp_w, ctrl_h);

            let pill_h = if ts <= 1.001 {
                MIN_TARGET_SIZE_DIP
            } else {
                (MIN_TARGET_SIZE_DIP * (1.0 + (ts - 1.0) * 0.2))
                    .round()
                    .max(ctrl_h)
            };
            let gap = 6.0;
            let single_row_pill_w = (inner_w - gap * 4.0) / 5.0;
            let pill_w = if single_row_pill_w >= 74.0 && ts <= 1.25 {
                single_row_pill_w
            } else {
                (78.0 * (1.0 + (ts - 1.0) * 0.18)).round().min(inner_w)
            };
            let mut pill_flow = FlowRow::new(inner_l, inner_r, step_flow.bottom() + 8.0, gap, 6.0);
            let toggle_hide = pill_flow.place(pill_w, pill_h);
            let toggle_disable_ddc = pill_flow.place(pill_w, pill_h);
            let toggle_hdr_sdr = pill_flow.place(pill_w, pill_h);
            let toggle_gamma = pill_flow.place(pill_w, pill_h);
            let toggle_extend_min = pill_flow.place(pill_w, pill_h);

            let mut bp_flow = FlowRow::new(inner_l, inner_r, pill_flow.bottom() + 8.0, 8.0, 6.0);
            let bp_lbl_w = (72.0 * (1.0 + (ts - 1.0) * 0.2)).round().min(inner_w);
            let bp_val_w = (44.0 * (1.0 + (ts - 1.0) * 0.2)).round();
            let bp_grp = bp_flow.place_group(
                &[bp_lbl_w, MIN_TARGET_SIZE_DIP, bp_val_w, MIN_TARGET_SIZE_DIP],
                FlowGroupSpec {
                    inner_gap: 2.0,
                    height: ctrl_h,
                },
            );

            let mut cal_flow = FlowRow::new(inner_l, inner_r, bp_flow.bottom() + 6.0, 6.0, 6.0);
            let cal_lbl_w = (96.0 * (1.0 + (ts - 1.0) * 0.2)).round().min(inner_w);
            let cal_label_rect = cal_flow.place(cal_lbl_w, ctrl_h);
            let cal_add_w = (62.0 * (1.0 + (ts - 1.0) * 0.15)).round().min(inner_w);
            let cal_add_btn = cal_flow.place(cal_add_w, ctrl_h);
            let cal_io_lbl_w = (26.0 * (1.0 + (ts - 1.0) * 0.2)).round();
            let cal_io_val_w = (38.0 * (1.0 + (ts - 1.0) * 0.2)).round();
            let cal_in_grp = cal_flow.place_group(
                &[
                    cal_io_lbl_w,
                    MIN_TARGET_SIZE_DIP,
                    cal_io_val_w,
                    MIN_TARGET_SIZE_DIP,
                ],
                FlowGroupSpec {
                    inner_gap: 2.0,
                    height: ctrl_h,
                },
            );
            let cal_out_grp = cal_flow.place_group(
                &[
                    cal_io_lbl_w,
                    MIN_TARGET_SIZE_DIP,
                    cal_io_val_w,
                    MIN_TARGET_SIZE_DIP,
                ],
                FlowGroupSpec {
                    inner_gap: 2.0,
                    height: ctrl_h,
                },
            );
            let cal_remove_btn = cal_flow.place(MIN_TARGET_SIZE_DIP, ctrl_h);
            let cal_reset_w = (54.0 * (1.0 + (ts - 1.0) * 0.15)).round().min(inner_w);
            let cal_reset_btn = cal_flow.place(cal_reset_w, ctrl_h);

            let is_quarantined = monitors_quarantined
                .get(monitor_cards.len())
                .copied()
                .unwrap_or(false);
            let (quarantine_badge_rect, clear_quarantine_btn, card_bot) = if is_quarantined {
                let q_top = cal_flow.bottom() + 8.0;
                let q_h = if ts <= 1.001 {
                    MIN_TARGET_SIZE_DIP
                } else {
                    (MIN_TARGET_SIZE_DIP * (1.0 + (ts - 1.0) * 0.2))
                        .round()
                        .max(ctrl_h)
                };
                let q_btn_w = (128.0 * (1.0 + (ts - 1.0) * 0.2)).round().min(inner_w);
                if inner_w >= q_btn_w + 96.0 {
                    let badge_r = rect(inner_l, q_top, inner_r - q_btn_w - 8.0, q_top + q_h);
                    let btn_r = rect(inner_r - q_btn_w, q_top, inner_r, q_top + q_h);
                    (Some(badge_r), Some(btn_r), q_top + q_h + 10.0)
                } else {
                    let badge_r = rect(inner_l, q_top, inner_r, q_top + q_h);
                    let btn_top = q_top + q_h + 6.0;
                    let btn_r = rect(
                        inner_l,
                        btn_top,
                        (inner_l + q_btn_w).min(inner_r),
                        btn_top + q_h,
                    );
                    (Some(badge_r), Some(btn_r), btn_top + q_h + 10.0)
                }
            } else {
                (None, None, cal_flow.bottom() + 10.0)
            };
            let card = rect(content_left, card_top, content_right, card_bot);
            monitor_cards.push(MonitorCardLayout {
                card,
                drag_handle,
                name_rect,
                badge_rect,
                info_rect,
                min_label_rect: min_grp[0],
                max_label_rect: max_grp[0],
                move_up,
                move_down,
                rename_btn,
                vcp_btn,
                min_minus: min_grp[1],
                min_val: min_grp[2],
                min_plus: min_grp[3],
                max_minus: max_grp[1],
                max_val: max_grp[2],
                max_plus: max_grp[3],
                toggle_hide,
                toggle_disable_ddc,
                toggle_hdr_sdr,
                toggle_gamma,
                toggle_extend_min,
                ext_min_bp_label_rect: bp_grp[0],
                ext_min_bp_minus: bp_grp[1],
                ext_min_bp_val: bp_grp[2],
                ext_min_bp_plus: bp_grp[3],
                cal_label_rect,
                cal_add_btn,
                cal_in_label_rect: cal_in_grp[0],
                cal_in_minus: cal_in_grp[1],
                cal_in_val: cal_in_grp[2],
                cal_in_plus: cal_in_grp[3],
                cal_out_label_rect: cal_out_grp[0],
                cal_out_minus: cal_out_grp[1],
                cal_out_val: cal_out_grp[2],
                cal_out_plus: cal_out_grp[3],
                cal_remove_btn,
                cal_reset_btn,
                quarantine_badge_rect,
                clear_quarantine_btn,
            });
            my = card_bot + card_gap;
        }
        let total_mon_h = if monitors_len == 0 {
            my.max(104.0 * row_scale) + 16.0
        } else {
            my + 4.0
        };

        // Features tab toggles (relative to y = 0.0)
        let features_card_h = if ts <= 1.001 {
            toggle_h + 24.0
        } else {
            let title_h = (22.0 * ts).ceil();
            let desc_h = (20.0 * ts * if ts > 1.25 { 1.6 } else { 1.0 }).ceil();
            (title_h + desc_h + 12.0).max(toggle_h + 24.0)
        };
        let feat_card_step = if ts <= 1.001 {
            54.0
        } else {
            features_card_h + 8.0
        };
        let total_features_h = 16.0 + feat_card_step * 5.0 + 12.0;

        // Time Adjustments tab (relative to y = 0.0)
        let mut ty = 12.0_f32;
        let mut time_rows = Vec::with_capacity(rules_len);
        for rule_idx in 0..rules_len {
            let inner_l = content_left + 10.0;
            let inner_r = content_right - 10.0;
            let inner_w = (inner_r - inner_l).max(80.0);
            let row_top = ty;
            let mut rflow = FlowRow::new(inner_l, inner_r, row_top + 10.0, 8.0, 6.0);
            let tval_w = (72.0 * (1.0 + (ts - 1.0) * 0.15)).round();
            let bval_w = (40.0 * (1.0 + (ts - 1.0) * 0.15)).round();
            let time_grp = rflow.place_group(
                &[MIN_TARGET_SIZE_DIP, tval_w, MIN_TARGET_SIZE_DIP],
                FlowGroupSpec {
                    inner_gap: 0.0,
                    height: ctrl_h,
                },
            );
            let bright_grp = rflow.place_group(
                &[MIN_TARGET_SIZE_DIP, bval_w, MIN_TARGET_SIZE_DIP],
                FlowGroupSpec {
                    inner_gap: 0.0,
                    height: ctrl_h,
                },
            );
            let sun_w = (76.0 * (1.0 + (ts - 1.0) * 0.15)).round().min(inner_w);
            let sun_btn = rflow.place(sun_w, ctrl_h);
            let mon_btn_w = (76.0 * (1.0 + (ts - 1.0) * 0.15)).round().min(inner_w);
            let monitors_btn = rflow.place(mon_btn_w, ctrl_h);
            let end_grp = rflow.place_group(
                &[toggle_w, MIN_TARGET_SIZE_DIP],
                FlowGroupSpec {
                    inner_gap: 8.0,
                    height: ctrl_h,
                },
            );
            let mut cur_bot = rflow.bottom() + 10.0;

            let expanded = expanded_time_rules.get(rule_idx).copied().unwrap_or(false);
            let mut monitor_rows = Vec::new();
            if expanded && monitors_len > 0 {
                let m_step = (ctrl_h + 6.0).round();
                let mut my = cur_bot + 4.0;
                for m_idx in 0..monitors_len {
                    let has_override = time_rule_monitor_overrides
                        .get(rule_idx * monitors_len + m_idx)
                        .copied()
                        .unwrap_or(false);
                    let m_reset_slot =
                        rect(inner_r - MIN_TARGET_SIZE_DIP, my, inner_r, my + ctrl_h);
                    let m_plus_r = m_reset_slot.left - 4.0;
                    let m_plus = rect(m_plus_r - MIN_TARGET_SIZE_DIP, my, m_plus_r, my + ctrl_h);
                    let m_val_w = (46.0 * (1.0 + (ts - 1.0) * 0.15)).round();
                    let m_val = rect(m_plus.left - m_val_w, my, m_plus.left, my + ctrl_h);
                    let m_minus = rect(
                        m_val.left - MIN_TARGET_SIZE_DIP,
                        my,
                        m_val.left,
                        my + ctrl_h,
                    );
                    let m_name = rect(
                        inner_l,
                        my,
                        (m_minus.left - 8.0).max(inner_l + 40.0),
                        my + ctrl_h,
                    );
                    monitor_rows.push(TimeRuleMonitorRowLayout {
                        name_rect: m_name,
                        minus: m_minus,
                        val: m_val,
                        plus: m_plus,
                        reset: has_override.then_some(m_reset_slot),
                    });
                    my += m_step;
                }
                cur_bot = my + 4.0;
            }

            time_rows.push(TimeRuleRowLayout {
                row: rect(content_left, row_top, content_right, cur_bot),
                time_minus: time_grp[0],
                time_val: time_grp[1],
                time_plus: time_grp[2],
                bright_minus: bright_grp[0],
                bright_val: bright_grp[1],
                bright_plus: bright_grp[2],
                sun_btn,
                monitors_btn,
                toggle: rect(
                    end_grp[0].left,
                    end_grp[0].top,
                    end_grp[0].right,
                    end_grp[0].top + toggle_h,
                ),
                remove_btn: end_grp[1],
                monitor_rows,
            });
            ty = cur_bot + 8.0;
        }
        let add_top = if rules_len == 0 {
            14.0 + (44.0 * row_scale).round()
        } else {
            ty + 4.0
        };
        let mut coord_flow = FlowRow::new(content_left, content_right, add_top, 8.0, 6.0);
        let add_btn_w = (116.0 * (1.0 + (ts - 1.0) * 0.15)).round().min(content_w);
        let add_btn_h = if ts <= 1.001 {
            30.0
        } else {
            (30.0 * (1.0 + (ts - 1.0) * 0.15)).round().max(ctrl_h)
        };
        let mut time_add_btn = coord_flow.place(add_btn_w, add_btn_h);
        let coord_lbl_w = (32.0 * (1.0 + (ts - 1.0) * 0.2)).round();
        let coord_val_w = (62.0 * (1.0 + (ts - 1.0) * 0.15)).round();
        let lat_grp = coord_flow.place_group(
            &[
                coord_lbl_w,
                MIN_TARGET_SIZE_DIP,
                coord_val_w,
                MIN_TARGET_SIZE_DIP,
            ],
            FlowGroupSpec {
                inner_gap: 2.0,
                height: ctrl_h,
            },
        );
        let lon_grp = coord_flow.place_group(
            &[
                coord_lbl_w,
                MIN_TARGET_SIZE_DIP,
                coord_val_w,
                MIN_TARGET_SIZE_DIP,
            ],
            FlowGroupSpec {
                inner_gap: 2.0,
                height: ctrl_h,
            },
        );
        let mut lat_label_rect = lat_grp[0];
        let mut lat_minus = lat_grp[1];
        let mut lat_val = lat_grp[2];
        let mut lat_plus = lat_grp[3];
        let mut lon_label_rect = lon_grp[0];
        let mut lon_minus = lon_grp[1];
        let mut lon_val = lon_grp[2];
        let mut lon_plus = lon_grp[3];

        // Scheduling Options card (stacked rows with helper captions for Continuous LERP & Sensor Mode)
        let opt_top = coord_flow.bottom() + 10.0;
        let opt_row_h = seg_h.max(MIN_TARGET_SIZE_DIP);
        let hint_h = (16.0 * row_scale).round();
        let opt_inner_l = content_left + 12.0;
        let opt_inner_r = content_right - 12.0;
        let opt_inner_w = (opt_inner_r - opt_inner_l).max(80.0);
        let speed_w = (104.0 * (1.0 + (ts - 1.0) * 0.15))
            .round()
            .min(opt_inner_w * 0.55);
        let prio_w = (142.0 * (1.0 + (ts - 1.0) * 0.15))
            .round()
            .min(opt_inner_w * 0.58);
        let wake_val_w = (46.0 * (1.0 + (ts - 1.0) * 0.15)).round();

        let mut oy = opt_top + 10.0;
        let mut time_speed_btn = rect(opt_inner_r - speed_w, oy, opt_inner_r, oy + opt_row_h);
        let mut time_speed_label_rect = rect(
            opt_inner_l,
            oy,
            (time_speed_btn.left - 8.0).max(opt_inner_l + 20.0),
            oy + opt_row_h,
        );
        oy += opt_row_h + 8.0;

        let mut time_animate_toggle = rect(opt_inner_r - toggle_w, oy, opt_inner_r, oy + toggle_h);
        let mut time_animate_label_rect = rect(
            opt_inner_l,
            oy,
            (time_animate_toggle.left - 8.0).max(opt_inner_l + 20.0),
            oy + 20.0 * row_scale,
        );
        let mut time_animate_hint_rect = rect(
            opt_inner_l,
            time_animate_label_rect.bottom + 1.0,
            (time_animate_toggle.left - 8.0).max(opt_inner_l + 20.0),
            time_animate_label_rect.bottom + 1.0 + hint_h,
        );
        oy = time_animate_hint_rect
            .bottom
            .max(time_animate_toggle.bottom)
            + 8.0;

        let mut time_priority_btn = rect(opt_inner_r - prio_w, oy, opt_inner_r, oy + opt_row_h);
        let mut time_priority_label_rect = rect(
            opt_inner_l,
            oy,
            (time_priority_btn.left - 8.0).max(opt_inner_l + 20.0),
            oy + 20.0 * row_scale,
        );
        let mut time_priority_hint_rect = rect(
            opt_inner_l,
            time_priority_label_rect.bottom + 1.0,
            (time_priority_btn.left - 8.0).max(opt_inner_l + 20.0),
            time_priority_label_rect.bottom + 1.0 + hint_h,
        );
        oy = time_priority_hint_rect.bottom.max(time_priority_btn.bottom) + 8.0;

        let mut time_startup_toggle = rect(opt_inner_r - toggle_w, oy, opt_inner_r, oy + toggle_h);
        let mut time_startup_label_rect = rect(
            opt_inner_l,
            oy,
            (time_startup_toggle.left - 8.0).max(opt_inner_l + 20.0),
            oy + opt_row_h,
        );
        oy += opt_row_h + 6.0;

        let mut time_wake_toggle = rect(opt_inner_r - toggle_w, oy, opt_inner_r, oy + toggle_h);
        let mut time_wake_label_rect = rect(
            opt_inner_l,
            oy,
            (time_wake_toggle.left - 8.0).max(opt_inner_l + 20.0),
            oy + opt_row_h,
        );
        oy += opt_row_h + 6.0;

        let mut time_wake_window_plus = rect(
            opt_inner_r - MIN_TARGET_SIZE_DIP,
            oy,
            opt_inner_r,
            oy + ctrl_h,
        );
        let mut time_wake_window_minus = rect(
            time_wake_window_plus.left - wake_val_w - MIN_TARGET_SIZE_DIP,
            oy,
            time_wake_window_plus.left - wake_val_w,
            oy + ctrl_h,
        );
        let mut time_wake_window_label_rect = rect(
            opt_inner_l,
            oy,
            (time_wake_window_minus.left - 8.0).max(opt_inner_l + 20.0),
            oy + ctrl_h,
        );
        oy += ctrl_h + 6.0;

        let mut time_pause_fs_toggle = rect(opt_inner_r - toggle_w, oy, opt_inner_r, oy + toggle_h);
        let mut time_pause_fs_label_rect = rect(
            opt_inner_l,
            oy,
            (time_pause_fs_toggle.left - 8.0).max(opt_inner_l + 20.0),
            oy + opt_row_h,
        );
        oy += opt_row_h + 10.0;
        let mut time_options_card = rect(content_left, opt_top, content_right, oy);

        // Idle Detection card
        let idle_top = time_options_card.bottom + 10.0;
        let mut iy = idle_top + 10.0;
        let mut time_idle_title_rect = rect(opt_inner_l, iy, opt_inner_r, iy + 22.0 * row_scale);
        iy = time_idle_title_rect.bottom + 6.0;

        let mut time_idle_enable_toggle =
            rect(opt_inner_r - toggle_w, iy, opt_inner_r, iy + toggle_h);
        let mut time_idle_enable_label_rect = rect(
            opt_inner_l,
            iy,
            (time_idle_enable_toggle.left - 8.0).max(opt_inner_l + 20.0),
            iy + opt_row_h,
        );
        iy += opt_row_h + 6.0;

        let mut time_idle_timeout_plus = rect(
            opt_inner_r - MIN_TARGET_SIZE_DIP,
            iy,
            opt_inner_r,
            iy + ctrl_h,
        );
        let mut time_idle_timeout_minus = rect(
            time_idle_timeout_plus.left - wake_val_w - MIN_TARGET_SIZE_DIP,
            iy,
            time_idle_timeout_plus.left - wake_val_w,
            iy + ctrl_h,
        );
        let mut time_idle_timeout_label_rect = rect(
            opt_inner_l,
            iy,
            (time_idle_timeout_minus.left - 8.0).max(opt_inner_l + 20.0),
            iy + ctrl_h,
        );
        iy += ctrl_h + 6.0;

        let mut time_idle_bright_plus = rect(
            opt_inner_r - MIN_TARGET_SIZE_DIP,
            iy,
            opt_inner_r,
            iy + ctrl_h,
        );
        let mut time_idle_bright_minus = rect(
            time_idle_bright_plus.left - wake_val_w - MIN_TARGET_SIZE_DIP,
            iy,
            time_idle_bright_plus.left - wake_val_w,
            iy + ctrl_h,
        );
        let mut time_idle_bright_label_rect = rect(
            opt_inner_l,
            iy,
            (time_idle_bright_minus.left - 8.0).max(opt_inner_l + 20.0),
            iy + ctrl_h,
        );
        iy += ctrl_h + 6.0;

        let mut time_idle_fs_toggle = rect(opt_inner_r - toggle_w, iy, opt_inner_r, iy + toggle_h);
        let mut time_idle_fs_label_rect = rect(
            opt_inner_l,
            iy,
            (time_idle_fs_toggle.left - 8.0).max(opt_inner_l + 20.0),
            iy + opt_row_h,
        );
        iy += opt_row_h + 6.0;

        let mut time_idle_media_toggle =
            rect(opt_inner_r - toggle_w, iy, opt_inner_r, iy + toggle_h);
        let mut time_idle_media_label_rect = rect(
            opt_inner_l,
            iy,
            (time_idle_media_toggle.left - 8.0).max(opt_inner_l + 20.0),
            iy + opt_row_h,
        );
        iy += opt_row_h + 10.0;
        let mut time_idle_card = rect(content_left, idle_top, content_right, iy);

        let total_time_h = time_idle_card.bottom + 12.0;

        // Hotkeys tab (relative to y = 0.0)
        let hotkeys_toggle_block_h = (36.0 * row_scale).round();
        let mut hy = 4.0_f32;
        let mut toggle_hotkeys_break_linked = rect(toggle_left, hy, content_right, hy + toggle_h);
        hy += hotkeys_toggle_block_h;
        let mut hotkey_rows = Vec::with_capacity(hotkeys_len);
        for i in 0..hotkeys_len {
            let has_conflict = hotkey_conflicts.get(i).copied().unwrap_or(false);
            let row_top = hy;
            let inner_l = content_left + 12.0;
            let inner_r = content_right - 12.0;
            let inner_w = (inner_r - inner_l).max(80.0);
            let top_y = row_top + 6.0;
            let badge_w = (112.0 * (1.0 + (ts - 1.0) * 0.15))
                .round()
                .min(inner_w * 0.5);
            let right_group_w = badge_w + 10.0 + toggle_w + 8.0 + MIN_TARGET_SIZE_DIP;
            let (
                name_rect,
                name_capture_rect,
                cancel_hint_rect,
                badge_rect,
                toggle,
                remove_btn,
                bot_start_y,
            ) = if inner_w - right_group_w >= 80.0 {
                let rm = rect(
                    inner_r - MIN_TARGET_SIZE_DIP,
                    top_y,
                    inner_r,
                    top_y + MIN_TARGET_SIZE_DIP,
                );
                let tg = rect(
                    rm.left - 8.0 - toggle_w,
                    top_y,
                    rm.left - 8.0,
                    top_y + toggle_h,
                );
                let bg = rect(
                    tg.left - 10.0 - badge_w,
                    top_y,
                    tg.left - 10.0,
                    top_y + MIN_TARGET_SIZE_DIP,
                );
                let nr = rect(
                    inner_l,
                    top_y,
                    (bg.left - 10.0).max(inner_l + 40.0),
                    top_y + MIN_TARGET_SIZE_DIP,
                );
                let hint_w = 80.0_f32.min((bg.left - inner_l - 46.0).max(40.0));
                let ch = rect(
                    (bg.left - 6.0 - hint_w).max(inner_l + 40.0),
                    top_y,
                    (bg.left - 6.0).max(inner_l + 42.0),
                    top_y + MIN_TARGET_SIZE_DIP,
                );
                let ncr = rect(
                    inner_l,
                    top_y,
                    (ch.left - 4.0).max(inner_l + 32.0),
                    top_y + MIN_TARGET_SIZE_DIP,
                );
                (nr, ncr, ch, bg, tg, rm, top_y + MIN_TARGET_SIZE_DIP + 4.0)
            } else {
                let name_h = (22.0 * row_scale).round();
                let nr = rect(inner_l, top_y, inner_r, top_y + name_h);
                let hint_w = 80.0_f32.min(inner_w * 0.45);
                let ch = rect(inner_r - hint_w, top_y, inner_r, top_y + name_h);
                let ncr = rect(
                    inner_l,
                    top_y,
                    (ch.left - 6.0).max(inner_l + 32.0),
                    top_y + name_h,
                );
                let mut hflow = FlowRow::new(inner_l, inner_r, nr.bottom + 4.0, 8.0, 6.0);
                let bg = hflow.place(badge_w.min(inner_w), ctrl_h);
                let tg_r = hflow.place(toggle_w, ctrl_h);
                let tg = rect(tg_r.left, tg_r.top, tg_r.right, tg_r.top + toggle_h);
                let rm = hflow.place(MIN_TARGET_SIZE_DIP, ctrl_h);
                (nr, ncr, ch, bg, tg, rm, hflow.bottom() + 4.0)
            };

            let mut bflow = FlowRow::new(inner_l, inner_r, bot_start_y, 6.0, 6.0);
            let act_w = (118.0 * (1.0 + (ts - 1.0) * 0.12)).round().min(inner_w);
            let tgt_w = (136.0 * (1.0 + (ts - 1.0) * 0.12)).round().min(inner_w);
            let action_btn = bflow.place(act_w, ctrl_h);
            let target_btn = bflow.place(tgt_w, ctrl_h);
            let pval_w = (112.0 * (1.0 + (ts - 1.0) * 0.12))
                .round()
                .min((inner_w - MIN_TARGET_SIZE_DIP * 2.0).max(48.0))
                .max(48.0);
            let preset_grp = bflow.place_group(
                &[MIN_TARGET_SIZE_DIP, pval_w, MIN_TARGET_SIZE_DIP],
                FlowGroupSpec {
                    inner_gap: 0.0,
                    height: ctrl_h,
                },
            );
            let conflict_div_y = bflow.bottom() + 4.0;
            let conflict_h = (20.0 * row_scale).round();
            let conflict_text_rect = rect(
                inner_l,
                conflict_div_y + 2.0,
                inner_r,
                conflict_div_y + 2.0 + conflict_h,
            );
            let row_bot = if has_conflict {
                conflict_text_rect.bottom + 4.0
            } else {
                bflow.bottom() + 6.0
            };
            hotkey_rows.push(HotkeyRowLayout {
                row: rect(content_left, row_top, content_right, row_bot),
                name_rect,
                name_capture_rect,
                cancel_hint_rect,
                conflict_div_y,
                conflict_text_rect,
                badge_rect,
                action_btn,
                target_btn,
                preset_minus: preset_grp[0],
                preset_val: preset_grp[1],
                preset_plus: preset_grp[2],
                toggle,
                remove_btn,
                #[cfg(test)]
                has_conflict,
            });
            hy = row_bot + 8.0;
        }
        let total_hotkeys_h = if hotkeys_len == 0 {
            hy + (84.0 * row_scale).round()
        } else {
            hy + 8.0
        };

        // Light Sensor tab (relative to y = 0.0)
        let sy0 = 18.0_f32;
        let mut toggle_light_sensor = rect(toggle_left, sy0, content_right, sy0 + toggle_h);
        let mut sensor_source_btns = make_segs2(sy0 + (38.0 * row_scale).round());
        let sbtn_w = MIN_TARGET_SIZE_DIP;
        let sbtn_h = ctrl_h;
        let sensor_val_w = (52.0 * (1.0 + (ts - 1.0) * 0.15)).round();
        let (
            mut sensor_min_lux_label_rect,
            mut sensor_min_lux_minus,
            mut sensor_min_lux_plus,
            mut sensor_max_lux_label_rect,
            mut sensor_max_lux_minus,
            mut sensor_max_lux_plus,
            mut sensor_min_bright_label_rect,
            mut sensor_min_bright_minus,
            mut sensor_min_bright_plus,
            mut sensor_max_bright_label_rect,
            mut sensor_max_bright_minus,
            mut sensor_max_bright_plus,
        ) = if content_w >= 400.0 && ts <= 1.25 {
            let col2_right = content_right;
            let col1_right = content_left + content_w * 0.48;
            let col2_left = content_left + content_w * 0.50 + 4.0;
            let sr1_y = sy0 + (80.0 * row_scale).round();
            let sr2_y = sy0 + (114.0 * row_scale).round();
            let min_lp = rect(col1_right - sbtn_w, sr1_y, col1_right, sr1_y + sbtn_h);
            let min_lm = rect(
                min_lp.left - 76.0,
                sr1_y,
                min_lp.left - 52.0,
                sr1_y + sbtn_h,
            );
            let min_ll = rect(
                content_left,
                sr1_y,
                (min_lm.left - 6.0).max(content_left + 20.0),
                sr1_y + sbtn_h,
            );
            let max_lp = rect(col2_right - sbtn_w, sr1_y, col2_right, sr1_y + sbtn_h);
            let max_lm = rect(
                max_lp.left - 76.0,
                sr1_y,
                max_lp.left - 52.0,
                sr1_y + sbtn_h,
            );
            let max_ll = rect(
                col2_left,
                sr1_y,
                (max_lm.left - 6.0).max(col2_left + 20.0),
                sr1_y + sbtn_h,
            );
            let min_bp = rect(col1_right - sbtn_w, sr2_y, col1_right, sr2_y + sbtn_h);
            let min_bm = rect(
                min_bp.left - 76.0,
                sr2_y,
                min_bp.left - 52.0,
                sr2_y + sbtn_h,
            );
            let min_bl = rect(
                content_left,
                sr2_y,
                (min_bm.left - 6.0).max(content_left + 20.0),
                sr2_y + sbtn_h,
            );
            let max_bp = rect(col2_right - sbtn_w, sr2_y, col2_right, sr2_y + sbtn_h);
            let max_bm = rect(
                max_bp.left - 76.0,
                sr2_y,
                max_bp.left - 52.0,
                sr2_y + sbtn_h,
            );
            let max_bl = rect(
                col2_left,
                sr2_y,
                (max_bm.left - 6.0).max(col2_left + 20.0),
                sr2_y + sbtn_h,
            );
            (
                min_ll, min_lm, min_lp, max_ll, max_lm, max_lp, min_bl, min_bm, min_bp, max_bl,
                max_bm, max_bp,
            )
        } else {
            let sstep = (sbtn_h + 8.0).max(32.0);
            let r1 = sy0 + (80.0 * row_scale).round();
            let r2 = r1 + sstep;
            let r3 = r2 + sstep;
            let r4 = r3 + sstep;
            let make_row = |y: f32| {
                let p = rect(content_right - sbtn_w, y, content_right, y + sbtn_h);
                let m = rect(
                    (p.left - sensor_val_w - sbtn_w).max(content_left + 60.0),
                    y,
                    (p.left - sensor_val_w).max(content_left + 60.0 + sbtn_w),
                    y + sbtn_h,
                );
                let l = rect(
                    content_left,
                    y,
                    (m.left - 6.0).max(content_left + 20.0),
                    y + sbtn_h,
                );
                (l, m, p)
            };
            let (min_ll, min_lm, min_lp) = make_row(r1);
            let (max_ll, max_lm, max_lp) = make_row(r2);
            let (min_bl, min_bm, min_bp) = make_row(r3);
            let (max_bl, max_bm, max_bp) = make_row(r4);
            (
                min_ll, min_lm, min_lp, max_ll, max_lm, max_lp, min_bl, min_bm, min_bp, max_bl,
                max_bm, max_bp,
            )
        };
        let sensor_card_h = if ts <= 1.001 {
            164.0
        } else {
            let reading_h = (24.0 * ts).ceil();
            let poll_h = (22.0 * ts).ceil();
            let axis_h = (18.0 * ts).ceil();
            (10.0 + reading_h + poll_h + 10.0 + 74.0 + 2.0 + axis_h + 8.0).max(164.0)
        };
        let total_sensor_h = sensor_max_bright_minus.bottom + 14.0 + sensor_card_h + 16.0;

        let about_link_h = if ts <= 1.001 {
            24.0
        } else {
            (24.0 * (1.0 + (ts - 1.0) * 0.2)).round().max(ctrl_h)
        };
        let about_card_h = if ts <= 1.001 {
            146.0
        } else {
            let title_h = (24.0 * ts).ceil();
            let sub_h = (20.0 * ts).ceil();
            let storage_h = (18.0 * ts).ceil();
            let links_top = 10.0 + title_h + sub_h + storage_h + 4.0;
            (links_top + about_link_h * 2.0 + 2.0 + 12.0).max((146.0 * row_scale).round())
        };
        let update_btn_h = if ts <= 1.001 {
            30.0
        } else {
            (30.0 * row_scale).round().max(ctrl_h)
        };
        let updates_card_h = if ts <= 1.001 {
            86.0
        } else {
            let title_h = (22.0 * ts).ceil();
            let status_h = (22.0 * ts).ceil();
            (10.0 + title_h + status_h + 12.0 + 6.0 + 14.0)
                .max(update_btn_h + 40.0)
                .max(86.0)
        };
        let memory_card_h = if ts <= 1.001 {
            134.0
        } else {
            let title_h = (24.0 * ts).ceil();
            let line_h = (20.0 * ts).ceil();
            let total_h = (22.0 * ts).ceil();
            (12.0 + title_h + 6.0 + line_h * 2.0 + 4.0 + total_h + 6.0 + 8.0 + 12.0).max(134.0)
        };
        let total_about_h = if ts <= 1.001 {
            about_card_h + 260.0 + 24.0
        } else {
            12.0 + about_card_h + 12.0 + updates_card_h + 12.0 + memory_card_h + 24.0
        };

        let max_scroll = match active_tab {
            SettingsTab::General => (total_general_h - vp_h).max(0.0),
            SettingsTab::Monitors => (total_mon_h - vp_h).max(0.0),
            SettingsTab::Features => (total_features_h - vp_h).max(0.0),
            SettingsTab::TimeAdjustments => (total_time_h - vp_h).max(0.0),
            SettingsTab::Hotkeys => (total_hotkeys_h - vp_h).max(0.0),
            SettingsTab::LightSensor => (total_sensor_h - vp_h).max(0.0),
            SettingsTab::About => (total_about_h - vp_h).max(0.0),
        };
        let clamped_scroll = scroll_y.clamp(0.0, max_scroll);

        // Shift General controls by viewport.top - gen_scroll
        let gen_dy = viewport.top
            - if active_tab == SettingsTab::General {
                clamped_scroll
            } else {
                0.0
            };
        if let Some(r) = &mut warning_banner_rect {
            shift_rect_y(r, gen_dy);
        }
        if let Some(r) = &mut warning_dismiss_btn {
            shift_rect_y(r, gen_dy);
        }
        shift_rect_y(&mut language_btn, gen_dy);
        for r in &mut language_option_rects {
            shift_rect_y(r, gen_dy);
        }
        for r in &mut theme_btns {
            shift_rect_y(r, gen_dy);
        }
        for r in &mut backdrop_btns {
            shift_rect_y(r, gen_dy);
        }
        for r in &mut overlay_style_btns {
            shift_rect_y(r, gen_dy);
        }
        for r in &mut tray_style_btns {
            shift_rect_y(r, gen_dy);
        }
        for r in &mut sleep_action_btns {
            shift_rect_y(r, gen_dy);
        }
        shift_rect_y(&mut taskbar_pos_btn, gen_dy);
        for r in &mut taskbar_scroll_btns {
            shift_rect_y(r, gen_dy);
        }
        shift_rect_y(&mut tray_middle_click_btn, gen_dy);
        shift_rect_y(&mut toggle_auto_launch, gen_dy);
        shift_rect_y(&mut toggle_linked, gen_dy);
        shift_rect_y(&mut toggle_percentage, gen_dy);
        shift_rect_y(&mut toggle_compact, gen_dy);
        shift_rect_y(&mut toggle_hide_lid, gen_dy);
        shift_rect_y(&mut toggle_hardware_rendering, gen_dy);
        shift_rect_y(&mut toggle_mock, gen_dy);
        shift_rect_y(&mut toggle_invert_scroll, gen_dy);
        shift_rect_y(&mut toggle_disable_overlay, gen_dy);
        shift_rect_y(&mut toggle_apply_brightness_startup, gen_dy);
        shift_rect_y(&mut toggle_auto_apply_brightness, gen_dy);
        if let Some(r) = &mut skip_auto_apply_label_rect {
            shift_rect_y(r, gen_dy);
        }
        for r in &mut skip_auto_apply_btns {
            shift_rect_y(r, gen_dy);
        }
        shift_rect_y(&mut toggle_ac_profile, gen_dy);
        shift_rect_y(&mut ac_level_label_rect, gen_dy);
        shift_rect_y(&mut ac_level_minus, gen_dy);
        shift_rect_y(&mut ac_level_plus, gen_dy);
        shift_rect_y(&mut toggle_battery_profile, gen_dy);
        shift_rect_y(&mut battery_level_label_rect, gen_dy);
        shift_rect_y(&mut battery_level_minus, gen_dy);
        shift_rect_y(&mut battery_level_plus, gen_dy);
        shift_rect_y(&mut scroll_step_label_rect, gen_dy);
        shift_rect_y(&mut scroll_minus, gen_dy);
        shift_rect_y(&mut scroll_plus, gen_dy);
        shift_rect_y(&mut overlay_timeout_label_rect, gen_dy);
        shift_rect_y(&mut overlay_timeout_minus, gen_dy);
        shift_rect_y(&mut overlay_timeout_plus, gen_dy);

        // Shift Monitors controls by viewport.top - mon_scroll
        let mon_dy = viewport.top
            - if active_tab == SettingsTab::Monitors {
                clamped_scroll
            } else {
                0.0
            };
        shift_rect_y(&mut toggle_sort_by_layout, mon_dy);
        if let Some(r) = &mut monitors_empty_card {
            shift_rect_y(r, mon_dy);
        }
        if let Some(r) = &mut monitors_retry_rect {
            shift_rect_y(r, mon_dy);
        }
        if let Some(r) = &mut monitors_troubleshoot_rect {
            shift_rect_y(r, mon_dy);
        }
        for c in &mut monitor_cards {
            shift_rect_y(&mut c.card, mon_dy);
            shift_rect_y(&mut c.drag_handle, mon_dy);
            shift_rect_y(&mut c.name_rect, mon_dy);
            shift_rect_y(&mut c.badge_rect, mon_dy);
            shift_rect_y(&mut c.info_rect, mon_dy);
            shift_rect_y(&mut c.min_label_rect, mon_dy);
            shift_rect_y(&mut c.max_label_rect, mon_dy);
            shift_rect_y(&mut c.move_up, mon_dy);
            shift_rect_y(&mut c.move_down, mon_dy);
            shift_rect_y(&mut c.rename_btn, mon_dy);
            shift_rect_y(&mut c.vcp_btn, mon_dy);
            shift_rect_y(&mut c.min_minus, mon_dy);
            shift_rect_y(&mut c.min_val, mon_dy);
            shift_rect_y(&mut c.min_plus, mon_dy);
            shift_rect_y(&mut c.max_minus, mon_dy);
            shift_rect_y(&mut c.max_val, mon_dy);
            shift_rect_y(&mut c.max_plus, mon_dy);
            shift_rect_y(&mut c.toggle_hide, mon_dy);
            shift_rect_y(&mut c.toggle_disable_ddc, mon_dy);
            shift_rect_y(&mut c.toggle_hdr_sdr, mon_dy);
            shift_rect_y(&mut c.toggle_gamma, mon_dy);
            shift_rect_y(&mut c.toggle_extend_min, mon_dy);
            shift_rect_y(&mut c.ext_min_bp_label_rect, mon_dy);
            shift_rect_y(&mut c.ext_min_bp_minus, mon_dy);
            shift_rect_y(&mut c.ext_min_bp_val, mon_dy);
            shift_rect_y(&mut c.ext_min_bp_plus, mon_dy);
            shift_rect_y(&mut c.cal_label_rect, mon_dy);
            shift_rect_y(&mut c.cal_add_btn, mon_dy);
            shift_rect_y(&mut c.cal_in_label_rect, mon_dy);
            shift_rect_y(&mut c.cal_in_minus, mon_dy);
            shift_rect_y(&mut c.cal_in_val, mon_dy);
            shift_rect_y(&mut c.cal_in_plus, mon_dy);
            shift_rect_y(&mut c.cal_out_label_rect, mon_dy);
            shift_rect_y(&mut c.cal_out_minus, mon_dy);
            shift_rect_y(&mut c.cal_out_val, mon_dy);
            shift_rect_y(&mut c.cal_out_plus, mon_dy);
            shift_rect_y(&mut c.cal_remove_btn, mon_dy);
            shift_rect_y(&mut c.cal_reset_btn, mon_dy);
            if let Some(r) = &mut c.quarantine_badge_rect {
                shift_rect_y(r, mon_dy);
            }
            if let Some(r) = &mut c.clear_quarantine_btn {
                shift_rect_y(r, mon_dy);
            }
        }

        // Features tab toggles (scrollable)
        let feat_scroll = if active_tab == SettingsTab::Features {
            clamped_scroll
        } else {
            0.0
        };
        let fy0 = viewport.top + 18.0 - feat_scroll;
        let feat_toggle_off = ((features_card_h - toggle_h) * 0.5 - 10.0).max(0.0);
        let mut toggle_feat_contrast = rect(
            toggle_left,
            fy0 + feat_toggle_off,
            content_right,
            fy0 + feat_toggle_off + toggle_h,
        );
        let mut toggle_feat_volume = rect(
            toggle_left,
            fy0 + feat_card_step + feat_toggle_off,
            content_right,
            fy0 + feat_card_step + feat_toggle_off + toggle_h,
        );
        let mut toggle_feat_input = rect(
            toggle_left,
            fy0 + feat_card_step * 2.0 + feat_toggle_off,
            content_right,
            fy0 + feat_card_step * 2.0 + feat_toggle_off + toggle_h,
        );
        let mut toggle_feat_power = rect(
            toggle_left,
            fy0 + feat_card_step * 3.0 + feat_toggle_off,
            content_right,
            fy0 + feat_card_step * 3.0 + feat_toggle_off + toggle_h,
        );
        let mut toggle_feat_check_current = rect(
            toggle_left,
            fy0 + feat_card_step * 4.0 + feat_toggle_off,
            content_right,
            fy0 + feat_card_step * 4.0 + feat_toggle_off + toggle_h,
        );

        // Shift Time Adjustments controls by viewport.top - time_scroll
        let time_dy = viewport.top
            - if active_tab == SettingsTab::TimeAdjustments {
                clamped_scroll
            } else {
                0.0
            };
        for row in &mut time_rows {
            shift_rect_y(&mut row.row, time_dy);
            shift_rect_y(&mut row.time_minus, time_dy);
            shift_rect_y(&mut row.time_val, time_dy);
            shift_rect_y(&mut row.time_plus, time_dy);
            shift_rect_y(&mut row.bright_minus, time_dy);
            shift_rect_y(&mut row.bright_val, time_dy);
            shift_rect_y(&mut row.bright_plus, time_dy);
            shift_rect_y(&mut row.sun_btn, time_dy);
            shift_rect_y(&mut row.monitors_btn, time_dy);
            shift_rect_y(&mut row.toggle, time_dy);
            shift_rect_y(&mut row.remove_btn, time_dy);
            for mr in &mut row.monitor_rows {
                shift_rect_y(&mut mr.name_rect, time_dy);
                shift_rect_y(&mut mr.minus, time_dy);
                shift_rect_y(&mut mr.val, time_dy);
                shift_rect_y(&mut mr.plus, time_dy);
                if let Some(r) = &mut mr.reset {
                    shift_rect_y(r, time_dy);
                }
            }
        }
        shift_rect_y(&mut time_add_btn, time_dy);
        shift_rect_y(&mut lat_label_rect, time_dy);
        shift_rect_y(&mut lat_minus, time_dy);
        shift_rect_y(&mut lat_val, time_dy);
        shift_rect_y(&mut lat_plus, time_dy);
        shift_rect_y(&mut lon_label_rect, time_dy);
        shift_rect_y(&mut lon_minus, time_dy);
        shift_rect_y(&mut lon_val, time_dy);
        shift_rect_y(&mut lon_plus, time_dy);
        shift_rect_y(&mut time_options_card, time_dy);
        shift_rect_y(&mut time_speed_label_rect, time_dy);
        shift_rect_y(&mut time_speed_btn, time_dy);
        shift_rect_y(&mut time_animate_label_rect, time_dy);
        shift_rect_y(&mut time_animate_hint_rect, time_dy);
        shift_rect_y(&mut time_animate_toggle, time_dy);
        shift_rect_y(&mut time_startup_label_rect, time_dy);
        shift_rect_y(&mut time_startup_toggle, time_dy);
        shift_rect_y(&mut time_priority_label_rect, time_dy);
        shift_rect_y(&mut time_priority_hint_rect, time_dy);
        shift_rect_y(&mut time_priority_btn, time_dy);
        shift_rect_y(&mut time_wake_label_rect, time_dy);
        shift_rect_y(&mut time_wake_toggle, time_dy);
        shift_rect_y(&mut time_wake_window_label_rect, time_dy);
        shift_rect_y(&mut time_wake_window_minus, time_dy);
        shift_rect_y(&mut time_wake_window_plus, time_dy);
        shift_rect_y(&mut time_idle_card, time_dy);
        shift_rect_y(&mut time_idle_title_rect, time_dy);
        shift_rect_y(&mut time_idle_enable_label_rect, time_dy);
        shift_rect_y(&mut time_idle_enable_toggle, time_dy);
        shift_rect_y(&mut time_idle_timeout_label_rect, time_dy);
        shift_rect_y(&mut time_idle_timeout_minus, time_dy);
        shift_rect_y(&mut time_idle_timeout_plus, time_dy);
        shift_rect_y(&mut time_idle_bright_label_rect, time_dy);
        shift_rect_y(&mut time_idle_bright_minus, time_dy);
        shift_rect_y(&mut time_idle_bright_plus, time_dy);
        shift_rect_y(&mut time_idle_fs_label_rect, time_dy);
        shift_rect_y(&mut time_idle_fs_toggle, time_dy);
        shift_rect_y(&mut time_idle_media_label_rect, time_dy);
        shift_rect_y(&mut time_idle_media_toggle, time_dy);
        shift_rect_y(&mut time_pause_fs_label_rect, time_dy);
        shift_rect_y(&mut time_pause_fs_toggle, time_dy);

        // Shift Hotkeys controls by viewport.top - hotkey_scroll
        let hk_dy = viewport.top
            - if active_tab == SettingsTab::Hotkeys {
                clamped_scroll
            } else {
                0.0
            };
        shift_rect_y(&mut toggle_hotkeys_break_linked, hk_dy);
        for row in &mut hotkey_rows {
            shift_rect_y(&mut row.row, hk_dy);
            shift_rect_y(&mut row.name_rect, hk_dy);
            shift_rect_y(&mut row.name_capture_rect, hk_dy);
            shift_rect_y(&mut row.cancel_hint_rect, hk_dy);
            row.conflict_div_y += hk_dy;
            shift_rect_y(&mut row.conflict_text_rect, hk_dy);
            shift_rect_y(&mut row.badge_rect, hk_dy);
            shift_rect_y(&mut row.action_btn, hk_dy);
            shift_rect_y(&mut row.target_btn, hk_dy);
            shift_rect_y(&mut row.preset_minus, hk_dy);
            shift_rect_y(&mut row.preset_val, hk_dy);
            shift_rect_y(&mut row.preset_plus, hk_dy);
            shift_rect_y(&mut row.toggle, hk_dy);
            shift_rect_y(&mut row.remove_btn, hk_dy);
        }

        // Shift Light Sensor controls by viewport.top - sensor_scroll
        let sensor_dy = viewport.top
            - if active_tab == SettingsTab::LightSensor {
                clamped_scroll
            } else {
                0.0
            };
        shift_rect_y(&mut toggle_light_sensor, sensor_dy);
        for r in &mut sensor_source_btns {
            shift_rect_y(r, sensor_dy);
        }
        shift_rect_y(&mut sensor_min_lux_label_rect, sensor_dy);
        shift_rect_y(&mut sensor_min_lux_minus, sensor_dy);
        shift_rect_y(&mut sensor_min_lux_plus, sensor_dy);
        shift_rect_y(&mut sensor_max_lux_label_rect, sensor_dy);
        shift_rect_y(&mut sensor_max_lux_minus, sensor_dy);
        shift_rect_y(&mut sensor_max_lux_plus, sensor_dy);
        shift_rect_y(&mut sensor_min_bright_label_rect, sensor_dy);
        shift_rect_y(&mut sensor_min_bright_minus, sensor_dy);
        shift_rect_y(&mut sensor_min_bright_plus, sensor_dy);
        shift_rect_y(&mut sensor_max_bright_label_rect, sensor_dy);
        shift_rect_y(&mut sensor_max_bright_minus, sensor_dy);
        shift_rect_y(&mut sensor_max_bright_plus, sensor_dy);

        // About tab (scrollable)
        let about_scroll = if active_tab == SettingsTab::About {
            clamped_scroll
        } else {
            0.0
        };
        let ay0 = viewport.top + 12.0 - about_scroll;
        let mut about_card_rect = rect(content_left, ay0, content_right, ay0 + about_card_h);
        let link_h = about_link_h;
        let link_y1 = if ts <= 1.001 {
            ay0 + 72.0
        } else {
            let title_h = (24.0 * ts).ceil();
            let sub_h = (20.0 * ts).ceil();
            let storage_h = (18.0 * ts).ceil();
            ay0 + 10.0 + title_h + sub_h + storage_h + 4.0
        };
        let link_y2 = link_y1 + link_h + 2.0;
        let intro_btn_w = (140.0 * (1.0 + (ts - 1.0) * 0.2))
            .round()
            .min((content_w - 28.0).max(80.0));
        let intro_btn_h = if ts <= 1.001 {
            28.0
        } else {
            (28.0 * (1.0 + (ts - 1.0) * 0.2)).round().max(ctrl_h)
        };
        let mut about_show_intro_btn = rect(
            content_right - 14.0 - intro_btn_w,
            ay0 + 12.0,
            content_right - 14.0,
            ay0 + 12.0 + intro_btn_h,
        );
        let mut about_github_link = rect(
            content_left + 14.0,
            link_y1,
            (content_left + 14.0 + (260.0 * (1.0 + (ts - 1.0) * 0.25)).round())
                .min(content_right - 14.0),
            link_y1 + link_h,
        );
        let mut about_troubleshoot_link = rect(
            content_left + 14.0,
            link_y2,
            (content_left + 14.0 + (260.0 * (1.0 + (ts - 1.0) * 0.25)).round())
                .min(content_right - 14.0),
            link_y2 + link_h,
        );
        let upd_y = about_card_rect.bottom + 32.0;
        let upd_w = 148.0_f32.min((content_w - 28.0).max(80.0));
        let mut update_btn = rect(
            content_right - 14.0 - upd_w,
            upd_y,
            content_right - 14.0,
            upd_y + update_btn_h,
        );

        if is_rtl {
            let m = |r: D2D_RECT_F| mirror_rect(r, width, true);
            sidebar_rect = m(sidebar_rect);
            brand_icon_center.x = width - brand_icon_center.x;
            brand_text_rect = m(brand_text_rect);
            sidebar_viewport = m(sidebar_viewport);
            section_title_rect = m(section_title_rect);
            for r in &mut tab_rects {
                *r = m(*r);
            }
            let new_cl = width - content_right;
            let new_cr = width - content_left;
            content_left = new_cl;
            content_right = new_cr;
            viewport = m(viewport);
            warning_banner_rect = warning_banner_rect.map(m);
            warning_dismiss_btn = warning_dismiss_btn.map(m);
            language_btn = m(language_btn);
            for r in &mut language_option_rects {
                *r = m(*r);
            }
            for r in &mut theme_btns {
                *r = m(*r);
            }
            for r in &mut backdrop_btns {
                *r = m(*r);
            }
            for r in &mut overlay_style_btns {
                *r = m(*r);
            }
            toggle_auto_launch = m(toggle_auto_launch);
            toggle_linked = m(toggle_linked);
            toggle_percentage = m(toggle_percentage);
            toggle_compact = m(toggle_compact);
            toggle_hide_lid = m(toggle_hide_lid);
            toggle_hardware_rendering = m(toggle_hardware_rendering);
            toggle_mock = m(toggle_mock);
            toggle_invert_scroll = m(toggle_invert_scroll);
            toggle_disable_overlay = m(toggle_disable_overlay);
            toggle_apply_brightness_startup = m(toggle_apply_brightness_startup);
            toggle_auto_apply_brightness = m(toggle_auto_apply_brightness);
            skip_auto_apply_label_rect = skip_auto_apply_label_rect.map(m);
            for r in &mut skip_auto_apply_btns {
                *r = m(*r);
            }
            toggle_ac_profile = m(toggle_ac_profile);
            ac_level_label_rect = m(ac_level_label_rect);
            ac_level_minus = m(ac_level_minus);
            ac_level_plus = m(ac_level_plus);
            toggle_battery_profile = m(toggle_battery_profile);
            battery_level_label_rect = m(battery_level_label_rect);
            battery_level_minus = m(battery_level_minus);
            battery_level_plus = m(battery_level_plus);
            for r in &mut taskbar_scroll_btns {
                *r = m(*r);
            }
            tray_middle_click_btn = m(tray_middle_click_btn);
            scroll_step_label_rect = m(scroll_step_label_rect);
            scroll_minus = m(scroll_minus);
            scroll_plus = m(scroll_plus);
            overlay_timeout_label_rect = m(overlay_timeout_label_rect);
            overlay_timeout_minus = m(overlay_timeout_minus);
            overlay_timeout_plus = m(overlay_timeout_plus);
            taskbar_pos_btn = m(taskbar_pos_btn);
            for r in &mut tray_style_btns {
                *r = m(*r);
            }
            for r in &mut sleep_action_btns {
                *r = m(*r);
            }
            open_settings_btn = m(open_settings_btn);
            reset_settings_btn = m(reset_settings_btn);
            reset_confirm_btn = reset_confirm_btn.map(m);
            reset_cancel_btn = reset_cancel_btn.map(m);
            generate_report_btn = generate_report_btn.map(m);
            toggle_sort_by_layout = m(toggle_sort_by_layout);
            for c in &mut monitor_cards {
                c.card = m(c.card);
                c.drag_handle = m(c.drag_handle);
                c.name_rect = m(c.name_rect);
                c.badge_rect = m(c.badge_rect);
                c.info_rect = m(c.info_rect);
                c.min_label_rect = m(c.min_label_rect);
                c.max_label_rect = m(c.max_label_rect);
                c.move_up = m(c.move_up);
                c.move_down = m(c.move_down);
                c.rename_btn = m(c.rename_btn);
                c.vcp_btn = m(c.vcp_btn);
                c.min_minus = m(c.min_minus);
                c.min_val = m(c.min_val);
                c.min_plus = m(c.min_plus);
                c.max_minus = m(c.max_minus);
                c.max_val = m(c.max_val);
                c.max_plus = m(c.max_plus);
                c.toggle_hide = m(c.toggle_hide);
                c.toggle_disable_ddc = m(c.toggle_disable_ddc);
                c.toggle_hdr_sdr = m(c.toggle_hdr_sdr);
                c.toggle_gamma = m(c.toggle_gamma);
                c.toggle_extend_min = m(c.toggle_extend_min);
                c.ext_min_bp_label_rect = m(c.ext_min_bp_label_rect);
                c.ext_min_bp_minus = m(c.ext_min_bp_minus);
                c.ext_min_bp_val = m(c.ext_min_bp_val);
                c.ext_min_bp_plus = m(c.ext_min_bp_plus);
                c.cal_label_rect = m(c.cal_label_rect);
                c.cal_add_btn = m(c.cal_add_btn);
                c.cal_in_label_rect = m(c.cal_in_label_rect);
                c.cal_in_minus = m(c.cal_in_minus);
                c.cal_in_val = m(c.cal_in_val);
                c.cal_in_plus = m(c.cal_in_plus);
                c.cal_out_label_rect = m(c.cal_out_label_rect);
                c.cal_out_minus = m(c.cal_out_minus);
                c.cal_out_val = m(c.cal_out_val);
                c.cal_out_plus = m(c.cal_out_plus);
                c.cal_remove_btn = m(c.cal_remove_btn);
                c.cal_reset_btn = m(c.cal_reset_btn);
                if let Some(r) = &mut c.quarantine_badge_rect {
                    *r = m(*r);
                }
                if let Some(r) = &mut c.clear_quarantine_btn {
                    *r = m(*r);
                }
            }
            toggle_feat_contrast = m(toggle_feat_contrast);
            toggle_feat_volume = m(toggle_feat_volume);
            toggle_feat_input = m(toggle_feat_input);
            toggle_feat_power = m(toggle_feat_power);
            toggle_feat_check_current = m(toggle_feat_check_current);
            for row in &mut time_rows {
                row.row = m(row.row);
                row.time_minus = m(row.time_minus);
                row.time_val = m(row.time_val);
                row.time_plus = m(row.time_plus);
                row.bright_minus = m(row.bright_minus);
                row.bright_val = m(row.bright_val);
                row.bright_plus = m(row.bright_plus);
                row.sun_btn = m(row.sun_btn);
                row.monitors_btn = m(row.monitors_btn);
                row.toggle = m(row.toggle);
                row.remove_btn = m(row.remove_btn);
                for mr in &mut row.monitor_rows {
                    mr.name_rect = m(mr.name_rect);
                    mr.minus = m(mr.minus);
                    mr.val = m(mr.val);
                    mr.plus = m(mr.plus);
                    mr.reset = mr.reset.map(m);
                }
            }
            time_add_btn = m(time_add_btn);
            lat_label_rect = m(lat_label_rect);
            lat_minus = m(lat_minus);
            lat_val = m(lat_val);
            lat_plus = m(lat_plus);
            lon_label_rect = m(lon_label_rect);
            lon_minus = m(lon_minus);
            lon_val = m(lon_val);
            lon_plus = m(lon_plus);
            time_options_card = m(time_options_card);
            time_speed_label_rect = m(time_speed_label_rect);
            time_speed_btn = m(time_speed_btn);
            time_animate_label_rect = m(time_animate_label_rect);
            time_animate_hint_rect = m(time_animate_hint_rect);
            time_animate_toggle = m(time_animate_toggle);
            time_startup_label_rect = m(time_startup_label_rect);
            time_startup_toggle = m(time_startup_toggle);
            time_wake_label_rect = m(time_wake_label_rect);
            time_wake_toggle = m(time_wake_toggle);
            time_wake_window_label_rect = m(time_wake_window_label_rect);
            time_wake_window_minus = m(time_wake_window_minus);
            time_wake_window_plus = m(time_wake_window_plus);
            time_priority_label_rect = m(time_priority_label_rect);
            time_priority_hint_rect = m(time_priority_hint_rect);
            time_priority_btn = m(time_priority_btn);
            time_idle_card = m(time_idle_card);
            time_idle_title_rect = m(time_idle_title_rect);
            time_idle_enable_label_rect = m(time_idle_enable_label_rect);
            time_idle_enable_toggle = m(time_idle_enable_toggle);
            time_idle_timeout_label_rect = m(time_idle_timeout_label_rect);
            time_idle_timeout_minus = m(time_idle_timeout_minus);
            time_idle_timeout_plus = m(time_idle_timeout_plus);
            time_idle_bright_label_rect = m(time_idle_bright_label_rect);
            time_idle_bright_minus = m(time_idle_bright_minus);
            time_idle_bright_plus = m(time_idle_bright_plus);
            time_idle_fs_label_rect = m(time_idle_fs_label_rect);
            time_idle_fs_toggle = m(time_idle_fs_toggle);
            time_idle_media_label_rect = m(time_idle_media_label_rect);
            time_idle_media_toggle = m(time_idle_media_toggle);
            time_pause_fs_label_rect = m(time_pause_fs_label_rect);
            time_pause_fs_toggle = m(time_pause_fs_toggle);
            for row in &mut hotkey_rows {
                row.row = m(row.row);
                row.name_rect = m(row.name_rect);
                row.name_capture_rect = m(row.name_capture_rect);
                row.cancel_hint_rect = m(row.cancel_hint_rect);
                row.conflict_text_rect = m(row.conflict_text_rect);
                row.badge_rect = m(row.badge_rect);
                row.action_btn = m(row.action_btn);
                row.target_btn = m(row.target_btn);
                row.preset_minus = m(row.preset_minus);
                row.preset_val = m(row.preset_val);
                row.preset_plus = m(row.preset_plus);
                row.toggle = m(row.toggle);
                row.remove_btn = m(row.remove_btn);
            }
            toggle_hotkeys_break_linked = m(toggle_hotkeys_break_linked);
            hotkey_add_btn = m(hotkey_add_btn);
            hotkey_step_label_rect = m(hotkey_step_label_rect);
            hotkey_step_minus = m(hotkey_step_minus);
            hotkey_step_plus = m(hotkey_step_plus);
            toggle_light_sensor = m(toggle_light_sensor);
            for r in &mut sensor_source_btns {
                *r = m(*r);
            }
            sensor_min_lux_label_rect = m(sensor_min_lux_label_rect);
            sensor_min_lux_minus = m(sensor_min_lux_minus);
            sensor_min_lux_plus = m(sensor_min_lux_plus);
            sensor_max_lux_label_rect = m(sensor_max_lux_label_rect);
            sensor_max_lux_minus = m(sensor_max_lux_minus);
            sensor_max_lux_plus = m(sensor_max_lux_plus);
            sensor_min_bright_label_rect = m(sensor_min_bright_label_rect);
            sensor_min_bright_minus = m(sensor_min_bright_minus);
            sensor_min_bright_plus = m(sensor_min_bright_plus);
            sensor_max_bright_label_rect = m(sensor_max_bright_label_rect);
            sensor_max_bright_minus = m(sensor_max_bright_minus);
            sensor_max_bright_plus = m(sensor_max_bright_plus);
            monitors_empty_card = monitors_empty_card.map(m);
            monitors_retry_rect = monitors_retry_rect.map(m);
            monitors_troubleshoot_rect = monitors_troubleshoot_rect.map(m);
            about_card_rect = m(about_card_rect);
            about_github_link = m(about_github_link);
            about_troubleshoot_link = m(about_troubleshoot_link);
            about_show_intro_btn = m(about_show_intro_btn);
            update_btn = m(update_btn);
            close_btn = m(close_btn);
        }

        Self {
            width,
            height,
            is_rtl,
            text_scale: ts,
            active_tab,
            sidebar_rect,
            brand_icon_center,
            brand_text_rect,
            sidebar_viewport,
            sidebar_scroll_y: clamped_sidebar_scroll,
            sidebar_max_scroll,
            tab_rects,
            content_left,
            content_right,
            section_title_rect,
            section_divider_y,
            viewport,
            scroll_y: clamped_scroll,
            max_scroll,
            features_card_h,
            sensor_card_h,
            updates_card_h,
            memory_card_h,
            warning_banner_rect,
            warning_dismiss_btn,
            language_btn,
            language_option_rects,
            theme_btns,
            backdrop_btns,
            overlay_style_btns,
            toggle_auto_launch,
            toggle_linked,
            toggle_percentage,
            toggle_compact,
            toggle_hide_lid,
            toggle_hardware_rendering,
            toggle_mock,
            toggle_invert_scroll,
            toggle_disable_overlay,
            toggle_apply_brightness_startup,
            toggle_auto_apply_brightness,
            skip_auto_apply_label_rect,
            skip_auto_apply_btns,
            toggle_ac_profile,
            ac_level_label_rect,
            ac_level_minus,
            ac_level_plus,
            toggle_battery_profile,
            battery_level_label_rect,
            battery_level_minus,
            battery_level_plus,
            taskbar_scroll_btns,
            tray_middle_click_btn,
            scroll_step_label_rect,
            scroll_minus,
            scroll_plus,
            overlay_timeout_label_rect,
            overlay_timeout_minus,
            overlay_timeout_plus,
            taskbar_pos_btn,
            tray_style_btns,
            sleep_action_btns,
            open_settings_btn,
            reset_settings_btn,
            reset_confirm_btn,
            reset_cancel_btn,
            generate_report_btn,
            toggle_sort_by_layout,
            monitors_empty_reason,
            monitors_empty_card,
            monitors_retry_rect,
            monitors_troubleshoot_rect,
            monitor_cards,
            toggle_feat_contrast,
            toggle_feat_volume,
            toggle_feat_input,
            toggle_feat_power,
            toggle_feat_check_current,
            time_rows,
            time_add_btn,
            lat_label_rect,
            lat_minus,
            lat_val,
            lat_plus,
            lon_label_rect,
            lon_minus,
            lon_val,
            lon_plus,
            time_options_card,
            time_speed_label_rect,
            time_speed_btn,
            time_animate_label_rect,
            time_animate_hint_rect,
            time_animate_toggle,
            time_startup_label_rect,
            time_startup_toggle,
            time_wake_label_rect,
            time_wake_toggle,
            time_wake_window_label_rect,
            time_wake_window_minus,
            time_wake_window_plus,
            time_wake_window_enabled,
            time_priority_label_rect,
            time_priority_hint_rect,
            time_priority_btn,
            time_idle_card,
            time_idle_title_rect,
            time_idle_enable_label_rect,
            time_idle_enable_toggle,
            time_idle_controls_enabled,
            time_idle_timeout_label_rect,
            time_idle_timeout_minus,
            time_idle_timeout_plus,
            time_idle_bright_label_rect,
            time_idle_bright_minus,
            time_idle_bright_plus,
            time_idle_fs_label_rect,
            time_idle_fs_toggle,
            time_idle_media_label_rect,
            time_idle_media_toggle,
            time_pause_fs_label_rect,
            time_pause_fs_toggle,
            toggle_hotkeys_break_linked,
            hotkey_rows,
            hotkey_add_btn,
            hotkey_step_label_rect,
            hotkey_step_minus,
            hotkey_step_plus,
            toggle_light_sensor,
            sensor_source_btns,
            sensor_min_lux_label_rect,
            sensor_min_lux_minus,
            sensor_min_lux_plus,
            sensor_max_lux_label_rect,
            sensor_max_lux_minus,
            sensor_max_lux_plus,
            sensor_min_bright_label_rect,
            sensor_min_bright_minus,
            sensor_min_bright_plus,
            sensor_max_bright_label_rect,
            sensor_max_bright_minus,
            sensor_max_bright_plus,
            about_card_rect,
            about_github_link,
            about_troubleshoot_link,
            about_show_intro_btn,
            update_btn,
            close_btn,
        }
    }

    pub fn hit_test(&self, x: f32, y: f32) -> SettingsHit {
        if hit_rect(self.close_btn, x, y) {
            return SettingsHit::CloseButton;
        }
        if hit_rect(self.sidebar_viewport, x, y) {
            for (i, tab_r) in self.tab_rects.iter().enumerate() {
                if hit_rect(*tab_r, x, y) {
                    return SettingsHit::Tab(SettingsTab::ALL[i]);
                }
            }
        }
        match self.active_tab {
            SettingsTab::General => {
                // Pinned footer controls are always reachable regardless of scroll offset.
                if hit_rect(self.open_settings_btn, x, y) {
                    return SettingsHit::OpenSettingsFile;
                }
                if let Some(confirm_r) = self.reset_confirm_btn
                    && hit_rect(confirm_r, x, y)
                {
                    return SettingsHit::ConfirmResetSettings;
                }
                if let Some(cancel_r) = self.reset_cancel_btn
                    && hit_rect(cancel_r, x, y)
                {
                    return SettingsHit::CancelResetSettings;
                }
                if self.reset_confirm_btn.is_none() && hit_rect(self.reset_settings_btn, x, y) {
                    return SettingsHit::ResetSettings;
                }
                if let Some(report_r) = self.generate_report_btn
                    && hit_rect(report_r, x, y)
                {
                    return SettingsHit::GenerateReport;
                }
                if !hit_rect(self.viewport, x, y) {
                    return SettingsHit::None;
                }
                if let Some(r) = self.warning_dismiss_btn
                    && hit_rect(r, x, y)
                {
                    return SettingsHit::DismissSettingsWarning;
                }
                if hit_rect(self.language_btn, x, y) {
                    return SettingsHit::LanguageSelector;
                }
                for (i, r) in self.language_option_rects.iter().enumerate() {
                    if hit_rect(*r, x, y) {
                        return SettingsHit::LanguageOption(i);
                    }
                }
                if hit_rect(self.theme_btns[0], x, y) {
                    return SettingsHit::ThemeSystem;
                }
                if hit_rect(self.theme_btns[1], x, y) {
                    return SettingsHit::ThemeDark;
                }
                if hit_rect(self.theme_btns[2], x, y) {
                    return SettingsHit::ThemeLight;
                }
                if hit_rect(self.backdrop_btns[0], x, y) {
                    return SettingsHit::BackdropMica;
                }
                if hit_rect(self.backdrop_btns[1], x, y) {
                    return SettingsHit::BackdropAcrylic;
                }
                if hit_rect(self.backdrop_btns[2], x, y) {
                    return SettingsHit::BackdropSolid;
                }
                if hit_rect(self.overlay_style_btns[0], x, y) {
                    return SettingsHit::OverlayStyleWin11;
                }
                if hit_rect(self.overlay_style_btns[1], x, y) {
                    return SettingsHit::OverlayStyleClassic;
                }
                if hit_rect(self.toggle_auto_launch, x, y) {
                    return SettingsHit::ToggleAutoLaunch;
                }
                if hit_rect(self.toggle_linked, x, y) {
                    return SettingsHit::ToggleLinked;
                }
                if hit_rect(self.toggle_percentage, x, y) {
                    return SettingsHit::TogglePercentage;
                }
                if hit_rect(self.toggle_compact, x, y) {
                    return SettingsHit::ToggleCompactPanel;
                }
                if hit_rect(self.toggle_hide_lid, x, y) {
                    return SettingsHit::ToggleHideClosedLid;
                }
                if hit_rect(self.toggle_hardware_rendering, x, y) {
                    return SettingsHit::ToggleHardwareRendering;
                }
                if hit_rect(self.toggle_mock, x, y) {
                    return SettingsHit::ToggleMock;
                }
                if hit_rect(self.toggle_invert_scroll, x, y) {
                    return SettingsHit::ToggleInvertScroll;
                }
                if hit_rect(self.toggle_disable_overlay, x, y) {
                    return SettingsHit::ToggleDisableOverlay;
                }
                if hit_rect(self.toggle_apply_brightness_startup, x, y) {
                    return SettingsHit::ToggleApplyBrightnessAtStartup;
                }
                if hit_rect(self.toggle_auto_apply_brightness, x, y) {
                    return SettingsHit::ToggleAutoApplyBrightness;
                }
                for (i, r) in self.skip_auto_apply_btns.iter().enumerate() {
                    if hit_rect(*r, x, y) {
                        return SettingsHit::ToggleSkipAutoApplyMonitor(i);
                    }
                }
                if hit_rect(self.toggle_ac_profile, x, y) {
                    return SettingsHit::ToggleAcBrightnessProfile;
                }
                if hit_rect(self.ac_level_minus, x, y) {
                    return SettingsHit::AcBrightnessMinus;
                }
                if hit_rect(self.ac_level_plus, x, y) {
                    return SettingsHit::AcBrightnessPlus;
                }
                if hit_rect(self.toggle_battery_profile, x, y) {
                    return SettingsHit::ToggleBatteryBrightnessProfile;
                }
                if hit_rect(self.battery_level_minus, x, y) {
                    return SettingsHit::BatteryBrightnessMinus;
                }
                if hit_rect(self.battery_level_plus, x, y) {
                    return SettingsHit::BatteryBrightnessPlus;
                }
                if hit_rect(self.taskbar_scroll_btns[0], x, y) {
                    return SettingsHit::TaskbarScrollOff;
                }
                if hit_rect(self.taskbar_scroll_btns[1], x, y) {
                    return SettingsHit::TaskbarScrollTrayOnly;
                }
                if hit_rect(self.taskbar_scroll_btns[2], x, y) {
                    return SettingsHit::TaskbarScrollFull;
                }
                if hit_rect(self.tray_middle_click_btn, x, y) {
                    return SettingsHit::TrayMiddleClickCycle;
                }
                if hit_rect(self.scroll_minus, x, y) {
                    return SettingsHit::ScrollMinus;
                }
                if hit_rect(self.scroll_plus, x, y) {
                    return SettingsHit::ScrollPlus;
                }
                if hit_rect(self.overlay_timeout_minus, x, y) {
                    return SettingsHit::OverlayTimeoutMinus;
                }
                if hit_rect(self.overlay_timeout_plus, x, y) {
                    return SettingsHit::OverlayTimeoutPlus;
                }
                if hit_rect(self.taskbar_pos_btn, x, y) {
                    return SettingsHit::TaskbarPosCycle;
                }
                if hit_rect(self.tray_style_btns[0], x, y) {
                    return SettingsHit::TrayStyleSun;
                }
                if hit_rect(self.tray_style_btns[1], x, y) {
                    return SettingsHit::TrayStylePercent;
                }
                if hit_rect(self.sleep_action_btns[0], x, y) {
                    return SettingsHit::SleepActionWindows;
                }
                if hit_rect(self.sleep_action_btns[1], x, y) {
                    return SettingsHit::SleepActionDdc;
                }
            }
            SettingsTab::Monitors => {
                if !hit_rect(self.viewport, x, y) {
                    return SettingsHit::None;
                }
                if hit_rect(self.toggle_sort_by_layout, x, y) {
                    return SettingsHit::ToggleSortByWindowsLayout;
                }
                if let Some(r) = self.monitors_retry_rect
                    && hit_rect(r, x, y)
                {
                    return SettingsHit::MonitorsRetry;
                }
                if let Some(r) = self.monitors_troubleshoot_rect
                    && hit_rect(r, x, y)
                {
                    return SettingsHit::MonitorsTroubleshootingLink;
                }
                for (i, c) in self.monitor_cards.iter().enumerate() {
                    if hit_rect(c.drag_handle, x, y) {
                        return SettingsHit::MonitorDragHandle(i);
                    }
                    if hit_rect(c.move_up, x, y) {
                        return SettingsHit::MonitorMoveUp(i);
                    }
                    if hit_rect(c.move_down, x, y) {
                        return SettingsHit::MonitorMoveDown(i);
                    }
                    if hit_rect(c.rename_btn, x, y) {
                        return SettingsHit::MonitorRename(i);
                    }
                    if hit_rect(c.vcp_btn, x, y) {
                        return SettingsHit::MonitorCycleVcp(i);
                    }
                    if hit_rect(c.min_minus, x, y) {
                        return SettingsHit::MonitorMinMinus(i);
                    }
                    if hit_rect(c.min_plus, x, y) {
                        return SettingsHit::MonitorMinPlus(i);
                    }
                    if hit_rect(c.max_minus, x, y) {
                        return SettingsHit::MonitorMaxMinus(i);
                    }
                    if hit_rect(c.max_plus, x, y) {
                        return SettingsHit::MonitorMaxPlus(i);
                    }
                    if hit_rect(c.toggle_hide, x, y) {
                        return SettingsHit::MonitorToggleHide(i);
                    }
                    if hit_rect(c.toggle_disable_ddc, x, y) {
                        return SettingsHit::MonitorToggleDisableDdc(i);
                    }
                    if hit_rect(c.toggle_hdr_sdr, x, y) {
                        return SettingsHit::MonitorToggleHdrSdr(i);
                    }
                    if hit_rect(c.toggle_gamma, x, y) {
                        return SettingsHit::MonitorToggleGamma(i);
                    }
                    if hit_rect(c.toggle_extend_min, x, y) {
                        return SettingsHit::MonitorToggleExtendMin(i);
                    }
                    if hit_rect(c.ext_min_bp_minus, x, y) {
                        return SettingsHit::MonitorExtMinBpMinus(i);
                    }
                    if hit_rect(c.ext_min_bp_plus, x, y) {
                        return SettingsHit::MonitorExtMinBpPlus(i);
                    }
                    if hit_rect(c.cal_add_btn, x, y) {
                        return SettingsHit::MonitorCalAdd(i);
                    }
                    if hit_rect(c.cal_in_minus, x, y) {
                        return SettingsHit::MonitorCalInputMinus(i);
                    }
                    if hit_rect(c.cal_in_plus, x, y) {
                        return SettingsHit::MonitorCalInputPlus(i);
                    }
                    if hit_rect(c.cal_out_minus, x, y) {
                        return SettingsHit::MonitorCalOutputMinus(i);
                    }
                    if hit_rect(c.cal_out_plus, x, y) {
                        return SettingsHit::MonitorCalOutputPlus(i);
                    }
                    if hit_rect(c.cal_remove_btn, x, y) {
                        return SettingsHit::MonitorCalRemove(i);
                    }
                    if hit_rect(c.cal_reset_btn, x, y) {
                        return SettingsHit::MonitorCalReset(i);
                    }
                    if let Some(r) = c.clear_quarantine_btn
                        && hit_rect(r, x, y)
                    {
                        return SettingsHit::MonitorClearQuarantine(i);
                    }
                }
            }
            SettingsTab::Features => {
                if !hit_rect(self.viewport, x, y) {
                    return SettingsHit::None;
                }
                if hit_rect(self.toggle_feat_contrast, x, y) {
                    return SettingsHit::ToggleFeatureContrast;
                }
                if hit_rect(self.toggle_feat_volume, x, y) {
                    return SettingsHit::ToggleFeatureVolume;
                }
                if hit_rect(self.toggle_feat_input, x, y) {
                    return SettingsHit::ToggleFeatureInput;
                }
                if hit_rect(self.toggle_feat_power, x, y) {
                    return SettingsHit::ToggleFeaturePower;
                }
                if hit_rect(self.toggle_feat_check_current, x, y) {
                    return SettingsHit::ToggleCheckCurrentValues;
                }
            }
            SettingsTab::TimeAdjustments => {
                if !hit_rect(self.viewport, x, y) {
                    return SettingsHit::None;
                }
                for (i, row) in self.time_rows.iter().enumerate() {
                    if hit_rect(row.time_minus, x, y) {
                        return SettingsHit::TimeRuleTimeMinus(i);
                    }
                    if hit_rect(row.time_val, x, y) {
                        return SettingsHit::TimeRuleEditTime(i);
                    }
                    if hit_rect(row.time_plus, x, y) {
                        return SettingsHit::TimeRuleTimePlus(i);
                    }
                    if hit_rect(row.bright_minus, x, y) {
                        return SettingsHit::TimeRuleBrightMinus(i);
                    }
                    if hit_rect(row.bright_plus, x, y) {
                        return SettingsHit::TimeRuleBrightPlus(i);
                    }
                    if hit_rect(row.sun_btn, x, y) {
                        return SettingsHit::TimeRuleCycleSun(i);
                    }
                    if hit_rect(row.monitors_btn, x, y) {
                        return SettingsHit::TimeRuleMonitorsToggle(i);
                    }
                    if hit_rect(row.remove_btn, x, y) {
                        return SettingsHit::TimeRuleRemove(i);
                    }
                    if hit_rect(row.toggle, x, y) {
                        return SettingsHit::TimeRuleToggle(i);
                    }
                    for (m_idx, mr) in row.monitor_rows.iter().enumerate() {
                        if hit_rect(mr.minus, x, y) {
                            return SettingsHit::TimeRuleMonitorMinus(i, m_idx);
                        }
                        if hit_rect(mr.plus, x, y) {
                            return SettingsHit::TimeRuleMonitorPlus(i, m_idx);
                        }
                        if let Some(reset_r) = mr.reset
                            && hit_rect(reset_r, x, y)
                        {
                            return SettingsHit::TimeRuleMonitorReset(i, m_idx);
                        }
                    }
                }
                if hit_rect(self.time_add_btn, x, y) {
                    return SettingsHit::TimeRuleAdd;
                }
                if hit_rect(self.lat_minus, x, y) {
                    return SettingsHit::SunCalcLatMinus;
                }
                if hit_rect(self.lat_val, x, y) {
                    return SettingsHit::SunCalcEditCoords;
                }
                if hit_rect(self.lat_plus, x, y) {
                    return SettingsHit::SunCalcLatPlus;
                }
                if hit_rect(self.lon_minus, x, y) {
                    return SettingsHit::SunCalcLonMinus;
                }
                if hit_rect(self.lon_val, x, y) {
                    return SettingsHit::SunCalcEditCoords;
                }
                if hit_rect(self.lon_plus, x, y) {
                    return SettingsHit::SunCalcLonPlus;
                }
                if hit_rect(self.time_speed_btn, x, y) {
                    return SettingsHit::TimeSpeedCycle;
                }
                if hit_rect(self.time_animate_toggle, x, y) {
                    return SettingsHit::TimeToggleAnimate;
                }
                if hit_rect(self.time_startup_toggle, x, y) {
                    return SettingsHit::TimeToggleStartupCheck;
                }
                if hit_rect(self.time_wake_toggle, x, y) {
                    return SettingsHit::TimeToggleWakeCatchup;
                }
                if self.time_wake_window_enabled {
                    if hit_rect(self.time_wake_window_minus, x, y) {
                        return SettingsHit::TimeWakeWindowMinus;
                    }
                    if hit_rect(self.time_wake_window_plus, x, y) {
                        return SettingsHit::TimeWakeWindowPlus;
                    }
                }
                if hit_rect(self.time_priority_btn, x, y) {
                    return SettingsHit::TimePriorityCycle;
                }
                if hit_rect(self.time_pause_fs_toggle, x, y) {
                    return SettingsHit::TimeTogglePauseFullscreen;
                }
                if hit_rect(self.time_idle_enable_toggle, x, y) {
                    return SettingsHit::TimeToggleIdleDetection;
                }
                if self.time_idle_controls_enabled {
                    if hit_rect(self.time_idle_timeout_minus, x, y) {
                        return SettingsHit::TimeIdleTimeoutMinus;
                    }
                    if hit_rect(self.time_idle_timeout_plus, x, y) {
                        return SettingsHit::TimeIdleTimeoutPlus;
                    }
                    if hit_rect(self.time_idle_bright_minus, x, y) {
                        return SettingsHit::TimeIdleBrightnessMinus;
                    }
                    if hit_rect(self.time_idle_bright_plus, x, y) {
                        return SettingsHit::TimeIdleBrightnessPlus;
                    }
                    if hit_rect(self.time_idle_fs_toggle, x, y) {
                        return SettingsHit::TimeToggleIdleBlockFullscreen;
                    }
                    if hit_rect(self.time_idle_media_toggle, x, y) {
                        return SettingsHit::TimeToggleIdleBlockMedia;
                    }
                }
            }
            SettingsTab::Hotkeys => {
                // Pinned footer controls are always reachable regardless of scroll offset.
                if hit_rect(self.hotkey_add_btn, x, y) {
                    return SettingsHit::HotkeyAdd;
                }
                if hit_rect(self.hotkey_step_minus, x, y) {
                    return SettingsHit::HotkeyStepMinus;
                }
                if hit_rect(self.hotkey_step_plus, x, y) {
                    return SettingsHit::HotkeyStepPlus;
                }
                if !hit_rect(self.viewport, x, y) {
                    return SettingsHit::None;
                }
                if hit_rect(self.toggle_hotkeys_break_linked, x, y) {
                    return SettingsHit::ToggleHotkeysBreakLinked;
                }
                for (i, row) in self.hotkey_rows.iter().enumerate() {
                    if hit_rect(row.remove_btn, x, y) {
                        return SettingsHit::HotkeyRemove(i);
                    }
                    if hit_rect(row.toggle, x, y) {
                        return SettingsHit::HotkeyToggle(i);
                    }
                    if hit_rect(row.badge_rect, x, y) {
                        return SettingsHit::HotkeyBadge(i);
                    }
                    if hit_rect(row.action_btn, x, y) {
                        return SettingsHit::HotkeyCycleAction(i);
                    }
                    if hit_rect(row.target_btn, x, y) {
                        return SettingsHit::HotkeyCycleTarget(i);
                    }
                    if hit_rect(row.preset_minus, x, y) {
                        return SettingsHit::HotkeyPresetMinus(i);
                    }
                    if hit_rect(row.preset_val, x, y) {
                        return SettingsHit::HotkeyEditVcp(i);
                    }
                    if hit_rect(row.preset_plus, x, y) {
                        return SettingsHit::HotkeyPresetPlus(i);
                    }
                }
            }
            SettingsTab::LightSensor => {
                if !hit_rect(self.viewport, x, y) {
                    return SettingsHit::None;
                }
                if hit_rect(self.toggle_light_sensor, x, y) {
                    return SettingsHit::ToggleLightSensor;
                }
                if hit_rect(self.sensor_source_btns[0], x, y) {
                    return SettingsHit::SensorSourceWindows;
                }
                if hit_rect(self.sensor_source_btns[1], x, y) {
                    return SettingsHit::SensorSourceFake;
                }
                if hit_rect(self.sensor_min_lux_minus, x, y) {
                    return SettingsHit::SensorMinLuxMinus;
                }
                if hit_rect(self.sensor_min_lux_plus, x, y) {
                    return SettingsHit::SensorMinLuxPlus;
                }
                if hit_rect(self.sensor_max_lux_minus, x, y) {
                    return SettingsHit::SensorMaxLuxMinus;
                }
                if hit_rect(self.sensor_max_lux_plus, x, y) {
                    return SettingsHit::SensorMaxLuxPlus;
                }
                if hit_rect(self.sensor_min_bright_minus, x, y) {
                    return SettingsHit::SensorMinBrightMinus;
                }
                if hit_rect(self.sensor_min_bright_plus, x, y) {
                    return SettingsHit::SensorMinBrightPlus;
                }
                if hit_rect(self.sensor_max_bright_minus, x, y) {
                    return SettingsHit::SensorMaxBrightMinus;
                }
                if hit_rect(self.sensor_max_bright_plus, x, y) {
                    return SettingsHit::SensorMaxBrightPlus;
                }
            }
            SettingsTab::About => {
                if !hit_rect(self.viewport, x, y) {
                    return SettingsHit::None;
                }
                if hit_rect(self.about_show_intro_btn, x, y) {
                    return SettingsHit::AboutShowIntro;
                }
                if hit_rect(self.about_github_link, x, y) {
                    return SettingsHit::AboutGitHubLink;
                }
                if hit_rect(self.about_troubleshoot_link, x, y) {
                    return SettingsHit::AboutTroubleshootingLink;
                }
                if hit_rect(self.update_btn, x, y) {
                    return SettingsHit::CheckOrApplyUpdate;
                }
            }
        }
        SettingsHit::None
    }

    /// Returns the index of the monitor card containing `(x, y)` in DIPs, if inside the viewport.
    pub fn monitor_card_index_at(&self, x: f32, y: f32) -> Option<usize> {
        if self.active_tab != SettingsTab::Monitors || !hit_rect(self.viewport, x, y) {
            return None;
        }
        self.monitor_cards
            .iter()
            .position(|c| hit_rect(c.card, x, y))
    }

    /// Returns the insertion slot (`0..=monitor_cards.len()`) for a monitor drag pointer at `y` DIPs.
    pub fn monitor_drag_insert_slot(&self, y: f32) -> usize {
        for (i, card) in self.monitor_cards.iter().enumerate() {
            let mid_y = (card.card.top + card.card.bottom) * 0.5;
            if y < mid_y {
                return i;
            }
        }
        self.monitor_cards.len()
    }

    /// Returns ordered interactive targets and their DIP rectangles in visual reading order for
    /// keyboard focus traversal and UI Automation tree construction.
    pub fn focus_order(&self, settings: &AppSettings) -> Vec<(SettingsHit, D2D_RECT_F)> {
        let mut items = Vec::new();
        for (i, &tab) in SettingsTab::ALL.iter().enumerate() {
            items.push((SettingsHit::Tab(tab), self.tab_rects[i]));
        }
        match self.active_tab {
            SettingsTab::General => {
                if let Some(r) = self.warning_dismiss_btn {
                    items.push((SettingsHit::DismissSettingsWarning, r));
                }
                items.push((SettingsHit::LanguageSelector, self.language_btn));
                for (i, &r) in self.language_option_rects.iter().enumerate() {
                    items.push((SettingsHit::LanguageOption(i), r));
                }
                items.push((SettingsHit::ThemeSystem, self.theme_btns[0]));
                items.push((SettingsHit::ThemeDark, self.theme_btns[1]));
                items.push((SettingsHit::ThemeLight, self.theme_btns[2]));
                items.push((SettingsHit::BackdropMica, self.backdrop_btns[0]));
                items.push((SettingsHit::BackdropAcrylic, self.backdrop_btns[1]));
                items.push((SettingsHit::BackdropSolid, self.backdrop_btns[2]));
                items.push((SettingsHit::OverlayStyleWin11, self.overlay_style_btns[0]));
                items.push((SettingsHit::OverlayStyleClassic, self.overlay_style_btns[1]));
                items.push((SettingsHit::TrayStyleSun, self.tray_style_btns[0]));
                items.push((SettingsHit::TrayStylePercent, self.tray_style_btns[1]));
                items.push((SettingsHit::SleepActionWindows, self.sleep_action_btns[0]));
                items.push((SettingsHit::SleepActionDdc, self.sleep_action_btns[1]));
                items.push((SettingsHit::TaskbarPosCycle, self.taskbar_pos_btn));
                items.push((SettingsHit::TaskbarScrollOff, self.taskbar_scroll_btns[0]));
                items.push((
                    SettingsHit::TaskbarScrollTrayOnly,
                    self.taskbar_scroll_btns[1],
                ));
                items.push((SettingsHit::TaskbarScrollFull, self.taskbar_scroll_btns[2]));
                items.push((
                    SettingsHit::TrayMiddleClickCycle,
                    self.tray_middle_click_btn,
                ));
                items.push((SettingsHit::ToggleAutoLaunch, self.toggle_auto_launch));
                items.push((SettingsHit::ToggleLinked, self.toggle_linked));
                items.push((SettingsHit::TogglePercentage, self.toggle_percentage));
                items.push((SettingsHit::ToggleCompactPanel, self.toggle_compact));
                items.push((SettingsHit::ToggleHideClosedLid, self.toggle_hide_lid));
                items.push((
                    SettingsHit::ToggleHardwareRendering,
                    self.toggle_hardware_rendering,
                ));
                items.push((SettingsHit::ToggleMock, self.toggle_mock));
                items.push((SettingsHit::ToggleInvertScroll, self.toggle_invert_scroll));
                items.push((
                    SettingsHit::ToggleDisableOverlay,
                    self.toggle_disable_overlay,
                ));
                items.push((
                    SettingsHit::ToggleApplyBrightnessAtStartup,
                    self.toggle_apply_brightness_startup,
                ));
                items.push((
                    SettingsHit::ToggleAutoApplyBrightness,
                    self.toggle_auto_apply_brightness,
                ));
                for (i, r) in self.skip_auto_apply_btns.iter().enumerate() {
                    items.push((SettingsHit::ToggleSkipAutoApplyMonitor(i), *r));
                }
                items.push((
                    SettingsHit::ToggleAcBrightnessProfile,
                    self.toggle_ac_profile,
                ));
                items.push((
                    SettingsHit::AcBrightnessMinus,
                    union_rects_pair(self.ac_level_minus, self.ac_level_plus),
                ));
                items.push((
                    SettingsHit::ToggleBatteryBrightnessProfile,
                    self.toggle_battery_profile,
                ));
                items.push((
                    SettingsHit::BatteryBrightnessMinus,
                    union_rects_pair(self.battery_level_minus, self.battery_level_plus),
                ));
                items.push((
                    SettingsHit::ScrollMinus,
                    union_rects_pair(self.scroll_minus, self.scroll_plus),
                ));
                items.push((
                    SettingsHit::OverlayTimeoutMinus,
                    union_rects_pair(self.overlay_timeout_minus, self.overlay_timeout_plus),
                ));
                items.push((SettingsHit::OpenSettingsFile, self.open_settings_btn));
                if let (Some(confirm_r), Some(cancel_r)) =
                    (self.reset_confirm_btn, self.reset_cancel_btn)
                {
                    items.push((SettingsHit::ConfirmResetSettings, confirm_r));
                    items.push((SettingsHit::CancelResetSettings, cancel_r));
                } else {
                    items.push((SettingsHit::ResetSettings, self.reset_settings_btn));
                    if let Some(report_r) = self.generate_report_btn {
                        items.push((SettingsHit::GenerateReport, report_r));
                    }
                }
            }
            SettingsTab::Monitors => {
                items.push((
                    SettingsHit::ToggleSortByWindowsLayout,
                    self.toggle_sort_by_layout,
                ));
                if let Some(r) = self.monitors_retry_rect {
                    items.push((SettingsHit::MonitorsRetry, r));
                }
                if let Some(r) = self.monitors_troubleshoot_rect {
                    items.push((SettingsHit::MonitorsTroubleshootingLink, r));
                }
                for (i, card) in self.monitor_cards.iter().enumerate() {
                    items.push((SettingsHit::MonitorRename(i), card.rename_btn));
                    items.push((SettingsHit::MonitorMoveUp(i), card.move_up));
                    items.push((SettingsHit::MonitorMoveDown(i), card.move_down));
                    items.push((
                        SettingsHit::MonitorMinMinus(i),
                        union_rects_triple(card.min_minus, card.min_val, card.min_plus),
                    ));
                    items.push((
                        SettingsHit::MonitorMaxMinus(i),
                        union_rects_triple(card.max_minus, card.max_val, card.max_plus),
                    ));
                    items.push((SettingsHit::MonitorCycleVcp(i), card.vcp_btn));
                    items.push((SettingsHit::MonitorToggleHide(i), card.toggle_hide));
                    items.push((
                        SettingsHit::MonitorToggleDisableDdc(i),
                        card.toggle_disable_ddc,
                    ));
                    items.push((SettingsHit::MonitorToggleHdrSdr(i), card.toggle_hdr_sdr));
                    items.push((SettingsHit::MonitorToggleGamma(i), card.toggle_gamma));
                    items.push((
                        SettingsHit::MonitorToggleExtendMin(i),
                        card.toggle_extend_min,
                    ));
                    items.push((
                        SettingsHit::MonitorExtMinBpMinus(i),
                        union_rects_triple(
                            card.ext_min_bp_minus,
                            card.ext_min_bp_val,
                            card.ext_min_bp_plus,
                        ),
                    ));
                    items.push((SettingsHit::MonitorCalAdd(i), card.cal_add_btn));
                    items.push((
                        SettingsHit::MonitorCalInputMinus(i),
                        union_rects_triple(card.cal_in_minus, card.cal_in_val, card.cal_in_plus),
                    ));
                    items.push((
                        SettingsHit::MonitorCalOutputMinus(i),
                        union_rects_triple(card.cal_out_minus, card.cal_out_val, card.cal_out_plus),
                    ));
                    items.push((SettingsHit::MonitorCalRemove(i), card.cal_remove_btn));
                    items.push((SettingsHit::MonitorCalReset(i), card.cal_reset_btn));
                    if let Some(r) = card.clear_quarantine_btn {
                        items.push((SettingsHit::MonitorClearQuarantine(i), r));
                    }
                }
            }
            SettingsTab::Features => {
                items.push((
                    SettingsHit::ToggleFeatureContrast,
                    self.toggle_feat_contrast,
                ));
                items.push((SettingsHit::ToggleFeatureVolume, self.toggle_feat_volume));
                items.push((SettingsHit::ToggleFeatureInput, self.toggle_feat_input));
                items.push((SettingsHit::ToggleFeaturePower, self.toggle_feat_power));
                items.push((
                    SettingsHit::ToggleCheckCurrentValues,
                    self.toggle_feat_check_current,
                ));
            }
            SettingsTab::TimeAdjustments => {
                for (i, row) in self.time_rows.iter().enumerate() {
                    items.push((
                        SettingsHit::TimeRuleTimeMinus(i),
                        union_rects_triple(row.time_minus, row.time_val, row.time_plus),
                    ));
                    if settings
                        .adjustment_times
                        .get(i)
                        .is_none_or(|r| r.sun_event.is_none())
                    {
                        items.push((SettingsHit::TimeRuleEditTime(i), row.time_val));
                    }
                    items.push((
                        SettingsHit::TimeRuleBrightMinus(i),
                        union_rects_triple(row.bright_minus, row.bright_val, row.bright_plus),
                    ));
                    items.push((SettingsHit::TimeRuleCycleSun(i), row.sun_btn));
                    items.push((SettingsHit::TimeRuleMonitorsToggle(i), row.monitors_btn));
                    items.push((SettingsHit::TimeRuleToggle(i), row.toggle));
                    items.push((SettingsHit::TimeRuleRemove(i), row.remove_btn));
                    for (m_idx, mr) in row.monitor_rows.iter().enumerate() {
                        items.push((
                            SettingsHit::TimeRuleMonitorMinus(i, m_idx),
                            union_rects_triple(mr.minus, mr.val, mr.plus),
                        ));
                        if let Some(reset_r) = mr.reset {
                            items.push((SettingsHit::TimeRuleMonitorReset(i, m_idx), reset_r));
                        }
                    }
                }
                items.push((SettingsHit::TimeRuleAdd, self.time_add_btn));
                items.push((
                    SettingsHit::SunCalcLatMinus,
                    union_rects_triple(self.lat_minus, self.lat_val, self.lat_plus),
                ));
                items.push((
                    SettingsHit::SunCalcLonMinus,
                    union_rects_triple(self.lon_minus, self.lon_val, self.lon_plus),
                ));
                items.push((SettingsHit::SunCalcEditCoords, self.lat_val));
                items.push((SettingsHit::TimeSpeedCycle, self.time_speed_btn));
                items.push((SettingsHit::TimeToggleAnimate, self.time_animate_toggle));
                items.push((SettingsHit::TimePriorityCycle, self.time_priority_btn));
                items.push((
                    SettingsHit::TimeToggleStartupCheck,
                    self.time_startup_toggle,
                ));
                items.push((SettingsHit::TimeToggleWakeCatchup, self.time_wake_toggle));
                if self.time_wake_window_enabled && settings.check_time_at_startup_after_sleep {
                    items.push((
                        SettingsHit::TimeWakeWindowMinus,
                        union_rects_pair(self.time_wake_window_minus, self.time_wake_window_plus),
                    ));
                }
                items.push((
                    SettingsHit::TimeTogglePauseFullscreen,
                    self.time_pause_fs_toggle,
                ));
                items.push((
                    SettingsHit::TimeToggleIdleDetection,
                    self.time_idle_enable_toggle,
                ));
                if self.time_idle_controls_enabled && settings.idle_detection_enabled {
                    items.push((
                        SettingsHit::TimeIdleTimeoutMinus,
                        union_rects_pair(self.time_idle_timeout_minus, self.time_idle_timeout_plus),
                    ));
                    items.push((
                        SettingsHit::TimeIdleBrightnessMinus,
                        union_rects_pair(self.time_idle_bright_minus, self.time_idle_bright_plus),
                    ));
                    items.push((
                        SettingsHit::TimeToggleIdleBlockFullscreen,
                        self.time_idle_fs_toggle,
                    ));
                    items.push((
                        SettingsHit::TimeToggleIdleBlockMedia,
                        self.time_idle_media_toggle,
                    ));
                }
            }
            SettingsTab::Hotkeys => {
                items.push((
                    SettingsHit::ToggleHotkeysBreakLinked,
                    self.toggle_hotkeys_break_linked,
                ));
                for (i, row) in self.hotkey_rows.iter().enumerate() {
                    items.push((SettingsHit::HotkeyBadge(i), row.badge_rect));
                    items.push((SettingsHit::HotkeyToggle(i), row.toggle));
                    items.push((SettingsHit::HotkeyRemove(i), row.remove_btn));
                    items.push((SettingsHit::HotkeyCycleAction(i), row.action_btn));
                    let action = settings
                        .hotkeys
                        .get(i)
                        .map(|hk| hk.action.as_str())
                        .unwrap_or("brightness_up");
                    if hotkey_action_has_target(action) {
                        items.push((SettingsHit::HotkeyCycleTarget(i), row.target_btn));
                    }
                    if hotkey_action_has_preset(action) {
                        items.push((
                            SettingsHit::HotkeyPresetMinus(i),
                            union_rects_triple(row.preset_minus, row.preset_val, row.preset_plus),
                        ));
                        if action == "set_vcp" {
                            items.push((SettingsHit::HotkeyEditVcp(i), row.preset_val));
                        }
                    }
                }
                items.push((SettingsHit::HotkeyAdd, self.hotkey_add_btn));
                items.push((
                    SettingsHit::HotkeyStepMinus,
                    union_rects_pair(self.hotkey_step_minus, self.hotkey_step_plus),
                ));
            }
            SettingsTab::LightSensor => {
                items.push((SettingsHit::ToggleLightSensor, self.toggle_light_sensor));
                items.push((SettingsHit::SensorSourceWindows, self.sensor_source_btns[0]));
                items.push((SettingsHit::SensorSourceFake, self.sensor_source_btns[1]));
                items.push((
                    SettingsHit::SensorMinLuxMinus,
                    union_rects_pair(self.sensor_min_lux_minus, self.sensor_min_lux_plus),
                ));
                items.push((
                    SettingsHit::SensorMaxLuxMinus,
                    union_rects_pair(self.sensor_max_lux_minus, self.sensor_max_lux_plus),
                ));
                items.push((
                    SettingsHit::SensorMinBrightMinus,
                    union_rects_pair(self.sensor_min_bright_minus, self.sensor_min_bright_plus),
                ));
                items.push((
                    SettingsHit::SensorMaxBrightMinus,
                    union_rects_pair(self.sensor_max_bright_minus, self.sensor_max_bright_plus),
                ));
            }
            SettingsTab::About => {
                items.push((SettingsHit::AboutShowIntro, self.about_show_intro_btn));
                items.push((SettingsHit::AboutGitHubLink, self.about_github_link));
                items.push((
                    SettingsHit::AboutTroubleshootingLink,
                    self.about_troubleshoot_link,
                ));
                items.push((SettingsHit::CheckOrApplyUpdate, self.update_btn));
            }
        }
        items.push((SettingsHit::CloseButton, self.close_btn));
        items
    }
}

fn hash_bool_slice(flags: &[bool]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in flags {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h ^ (flags.len() as u64)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsLayoutKey {
    pub width_bits: u32,
    pub height_bits: u32,
    pub active_tab: SettingsTab,
    pub monitors_len: usize,
    pub monitors_empty_reason: Option<EmptyDisplayReason>,
    pub monitors_quarantined_hash: u64,
    pub rules_len: usize,
    pub expanded_time_rules_hash: u64,
    pub time_rule_monitor_overrides_hash: u64,
    pub time_wake_window_enabled: bool,
    pub time_idle_controls_enabled: bool,
    pub hotkeys_len: usize,
    pub hotkey_conflicts_hash: u64,
    pub scroll_y_bits: u32,
    pub sidebar_scroll_y_bits: u32,
    pub reset_confirm_pending: bool,
    pub has_warning_banner: bool,
    pub text_scale_bits: u32,
    pub is_rtl: bool,
    pub language_dropdown_open: bool,
}

impl SettingsLayoutKey {
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_time_flags(
        width: f32,
        height: f32,
        active_tab: SettingsTab,
        monitors_len: usize,
        monitors_empty_reason: Option<EmptyDisplayReason>,
        monitors_quarantined: &[bool],
        rules_len: usize,
        expanded_time_rules: &[bool],
        time_rule_monitor_overrides: &[bool],
        time_wake_window_enabled: bool,
        time_idle_controls_enabled: bool,
        hotkeys_len: usize,
        hotkey_conflicts: &[bool],
        scroll_y: f32,
        sidebar_scroll_y: f32,
        reset_confirm_pending: bool,
        has_warning_banner: bool,
        text_scale: f32,
        is_rtl: bool,
        language_dropdown_open: bool,
    ) -> Self {
        Self {
            width_bits: width.to_bits(),
            height_bits: height.to_bits(),
            active_tab,
            monitors_len,
            monitors_empty_reason,
            monitors_quarantined_hash: hash_bool_slice(monitors_quarantined),
            rules_len,
            expanded_time_rules_hash: hash_bool_slice(expanded_time_rules),
            time_rule_monitor_overrides_hash: hash_bool_slice(time_rule_monitor_overrides),
            time_wake_window_enabled,
            time_idle_controls_enabled,
            hotkeys_len,
            hotkey_conflicts_hash: hash_bool_slice(hotkey_conflicts),
            scroll_y_bits: scroll_y.to_bits(),
            sidebar_scroll_y_bits: sidebar_scroll_y.to_bits(),
            reset_confirm_pending,
            has_warning_banner,
            text_scale_bits: text_scale.to_bits(),
            is_rtl,
            language_dropdown_open,
        }
    }
}

/// Keyed cache for [`SettingsLayout`] so `WM_MOUSEMOVE` hover hit-testing and
/// `draw_settings_window` share the same computed geometry without redundant recomputation.
#[derive(Debug, Default)]
pub struct SettingsLayoutCache {
    cached: Option<(SettingsLayoutKey, SettingsLayout)>,
    #[cfg(test)]
    recompute_count: usize,
}

impl SettingsLayoutCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn invalidate(&mut self) {
        self.cached = None;
    }

    pub fn cached(&self) -> Option<&SettingsLayout> {
        self.cached.as_ref().map(|(_, layout)| layout)
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn get_or_compute(
        &mut self,
        width: f32,
        height: f32,
        active_tab: SettingsTab,
        monitors_len: usize,
        rules_len: usize,
        hotkeys_len: usize,
        hotkey_conflicts: &[bool],
        scroll_y: f32,
        reset_confirm_pending: bool,
        has_warning_banner: bool,
    ) -> &SettingsLayout {
        self.get_or_compute_with_options(
            width,
            height,
            active_tab,
            monitors_len,
            rules_len,
            hotkeys_len,
            hotkey_conflicts,
            scroll_y,
            reset_confirm_pending,
            has_warning_banner,
            1.0,
            false,
            false,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn get_or_compute_with_options(
        &mut self,
        width: f32,
        height: f32,
        active_tab: SettingsTab,
        monitors_len: usize,
        rules_len: usize,
        hotkeys_len: usize,
        hotkey_conflicts: &[bool],
        scroll_y: f32,
        reset_confirm_pending: bool,
        has_warning_banner: bool,
        text_scale: f32,
        is_rtl: bool,
        language_dropdown_open: bool,
    ) -> &SettingsLayout {
        let monitors_empty_reason = if monitors_len == 0 {
            Some(EmptyDisplayReason::NoDisplays)
        } else {
            None
        };
        self.get_or_compute_with_empty_reason(
            width,
            height,
            active_tab,
            monitors_len,
            monitors_empty_reason,
            rules_len,
            hotkeys_len,
            hotkey_conflicts,
            scroll_y,
            reset_confirm_pending,
            has_warning_banner,
            text_scale,
            is_rtl,
            language_dropdown_open,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn get_or_compute_with_empty_reason(
        &mut self,
        width: f32,
        height: f32,
        active_tab: SettingsTab,
        monitors_len: usize,
        monitors_empty_reason: Option<EmptyDisplayReason>,
        rules_len: usize,
        hotkeys_len: usize,
        hotkey_conflicts: &[bool],
        scroll_y: f32,
        reset_confirm_pending: bool,
        has_warning_banner: bool,
        text_scale: f32,
        is_rtl: bool,
        language_dropdown_open: bool,
    ) -> &SettingsLayout {
        self.get_or_compute_with_sidebar_scroll(
            width,
            height,
            active_tab,
            monitors_len,
            monitors_empty_reason,
            rules_len,
            hotkeys_len,
            hotkey_conflicts,
            scroll_y,
            0.0,
            reset_confirm_pending,
            has_warning_banner,
            text_scale,
            is_rtl,
            language_dropdown_open,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn get_or_compute_with_sidebar_scroll(
        &mut self,
        width: f32,
        height: f32,
        active_tab: SettingsTab,
        monitors_len: usize,
        monitors_empty_reason: Option<EmptyDisplayReason>,
        rules_len: usize,
        hotkeys_len: usize,
        hotkey_conflicts: &[bool],
        scroll_y: f32,
        sidebar_scroll_y: f32,
        reset_confirm_pending: bool,
        has_warning_banner: bool,
        text_scale: f32,
        is_rtl: bool,
        language_dropdown_open: bool,
    ) -> &SettingsLayout {
        self.get_or_compute_with_expanded_rules(
            width,
            height,
            active_tab,
            monitors_len,
            monitors_empty_reason,
            rules_len,
            &[],
            hotkeys_len,
            hotkey_conflicts,
            scroll_y,
            sidebar_scroll_y,
            reset_confirm_pending,
            has_warning_banner,
            text_scale,
            is_rtl,
            language_dropdown_open,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn get_or_compute_with_expanded_rules(
        &mut self,
        width: f32,
        height: f32,
        active_tab: SettingsTab,
        monitors_len: usize,
        monitors_empty_reason: Option<EmptyDisplayReason>,
        rules_len: usize,
        expanded_time_rules: &[bool],
        hotkeys_len: usize,
        hotkey_conflicts: &[bool],
        scroll_y: f32,
        sidebar_scroll_y: f32,
        reset_confirm_pending: bool,
        has_warning_banner: bool,
        text_scale: f32,
        is_rtl: bool,
        language_dropdown_open: bool,
    ) -> &SettingsLayout {
        self.get_or_compute_with_monitor_flags(
            width,
            height,
            active_tab,
            monitors_len,
            monitors_empty_reason,
            &[],
            rules_len,
            expanded_time_rules,
            hotkeys_len,
            hotkey_conflicts,
            scroll_y,
            sidebar_scroll_y,
            reset_confirm_pending,
            has_warning_banner,
            text_scale,
            is_rtl,
            language_dropdown_open,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn get_or_compute_with_monitor_flags(
        &mut self,
        width: f32,
        height: f32,
        active_tab: SettingsTab,
        monitors_len: usize,
        monitors_empty_reason: Option<EmptyDisplayReason>,
        monitors_quarantined: &[bool],
        rules_len: usize,
        expanded_time_rules: &[bool],
        hotkeys_len: usize,
        hotkey_conflicts: &[bool],
        scroll_y: f32,
        sidebar_scroll_y: f32,
        reset_confirm_pending: bool,
        has_warning_banner: bool,
        text_scale: f32,
        is_rtl: bool,
        language_dropdown_open: bool,
    ) -> &SettingsLayout {
        self.get_or_compute_with_time_flags(
            width,
            height,
            active_tab,
            monitors_len,
            monitors_empty_reason,
            monitors_quarantined,
            rules_len,
            expanded_time_rules,
            &[],
            true,
            true,
            hotkeys_len,
            hotkey_conflicts,
            scroll_y,
            sidebar_scroll_y,
            reset_confirm_pending,
            has_warning_banner,
            text_scale,
            is_rtl,
            language_dropdown_open,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn get_or_compute_with_time_flags(
        &mut self,
        width: f32,
        height: f32,
        active_tab: SettingsTab,
        monitors_len: usize,
        monitors_empty_reason: Option<EmptyDisplayReason>,
        monitors_quarantined: &[bool],
        rules_len: usize,
        expanded_time_rules: &[bool],
        time_rule_monitor_overrides: &[bool],
        time_wake_window_enabled: bool,
        time_idle_controls_enabled: bool,
        hotkeys_len: usize,
        hotkey_conflicts: &[bool],
        scroll_y: f32,
        sidebar_scroll_y: f32,
        reset_confirm_pending: bool,
        has_warning_banner: bool,
        text_scale: f32,
        is_rtl: bool,
        language_dropdown_open: bool,
    ) -> &SettingsLayout {
        let key = SettingsLayoutKey::new_with_time_flags(
            width,
            height,
            active_tab,
            monitors_len,
            monitors_empty_reason,
            monitors_quarantined,
            rules_len,
            expanded_time_rules,
            time_rule_monitor_overrides,
            time_wake_window_enabled,
            time_idle_controls_enabled,
            hotkeys_len,
            hotkey_conflicts,
            scroll_y,
            sidebar_scroll_y,
            reset_confirm_pending,
            has_warning_banner,
            text_scale,
            is_rtl,
            language_dropdown_open,
        );
        let hit = self.cached.as_ref().is_some_and(|(k, _)| *k == key);
        if !hit {
            let layout = SettingsLayout::compute_with_time_flags(
                width,
                height,
                active_tab,
                monitors_len,
                monitors_empty_reason,
                monitors_quarantined,
                rules_len,
                expanded_time_rules,
                time_rule_monitor_overrides,
                time_wake_window_enabled,
                time_idle_controls_enabled,
                hotkeys_len,
                hotkey_conflicts,
                scroll_y,
                sidebar_scroll_y,
                reset_confirm_pending,
                has_warning_banner,
                text_scale,
                is_rtl,
                language_dropdown_open,
            );
            self.cached = Some((key, layout));
            #[cfg(test)]
            {
                self.recompute_count += 1;
            }
        }
        &self.cached.as_ref().expect("just populated").1
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PanelLayoutKey {
    width_bits: u32,
    text_scale_bits: u32,
    max_height_bits: Option<u32>,
    scroll_y_bits: u32,
    is_rtl: bool,
    monitors_len: usize,
    expanded_len: usize,
    compact_panel: bool,
    show_percentage: bool,
    hide_closed_lid: bool,
    lid_closed: bool,
    enable_contrast: bool,
    enable_volume: bool,
    enable_input_switch: bool,
    enable_power: bool,
    hidden_len: usize,
    all_locked: bool,
    has_banner: bool,
    banner_show_retry: bool,
    banner_has_quarantine: bool,
    monitor_state_hash: u64,
}

impl PanelLayoutKey {
    #[allow(clippy::too_many_arguments)]
    fn from_inputs(
        width: f32,
        text_scale: f32,
        max_height: Option<f32>,
        scroll_y: f32,
        is_rtl: bool,
        monitors: &[MonitorInfo],
        expanded_features: &HashSet<String>,
        settings: &AppSettings,
        lid_closed: bool,
        banner: Option<&PanelBanner>,
    ) -> Self {
        let mut hasher = DefaultHasher::new();
        monitors.len().hash(&mut hasher);
        for m in monitors {
            m.id.hash(&mut hasher);
            m.key.hash(&mut hasher);
            m.is_internal.hash(&mut hasher);
            m.is_hdr.hash(&mut hasher);
            std::mem::discriminant(&m.monitor_type).hash(&mut hasher);
            m.disabled.hash(&mut hasher);
            m.supports_contrast.hash(&mut hasher);
            m.supports_volume.hash(&mut hasher);
            m.supports_input.hash(&mut hasher);
            m.supports_power.hash(&mut hasher);
            m.inputs.len().hash(&mut hasher);
            for inp in &m.inputs {
                inp.code.hash(&mut hasher);
                inp.label.hash(&mut hasher);
            }
            expanded_features.contains(&m.id).hash(&mut hasher);
            settings
                .hidden_displays
                .iter()
                .any(|h| h == &m.id || h == &m.key)
                .hash(&mut hasher);
            m.gamma_brightness.is_some().hash(&mut hasher);
            m.sdr_white_level_nits.is_some().hash(&mut hasher);
            settings
                .gamma_as_main_slider
                .iter()
                .any(|k| k == &m.id || k == &m.key)
                .hash(&mut hasher);
            settings
                .sdr_as_main_slider
                .iter()
                .any(|k| k == &m.id || k == &m.key)
                .hash(&mut hasher);
            settings
                .disabled_ddc_displays
                .iter()
                .any(|k| k == &m.id || k == &m.key)
                .hash(&mut hasher);
            monitor_badge_text(m, settings).hash(&mut hasher);
        }
        let monitor_state_hash = hasher.finish();

        Self {
            width_bits: width.to_bits(),
            text_scale_bits: text_scale.to_bits(),
            max_height_bits: max_height.map(f32::to_bits),
            scroll_y_bits: scroll_y.to_bits(),
            is_rtl,
            monitors_len: monitors.len(),
            expanded_len: expanded_features.len(),
            compact_panel: settings.compact_panel,
            show_percentage: settings.show_percentage,
            hide_closed_lid: settings.hide_closed_lid,
            lid_closed,
            enable_contrast: settings.enable_contrast,
            enable_volume: settings.enable_volume,
            enable_input_switch: settings.enable_input_switch,
            enable_power: settings.enable_power,
            hidden_len: settings.hidden_displays.len(),
            all_locked: !monitors.is_empty()
                && monitors.iter().all(|m| is_monitor_locked(m, settings)),
            has_banner: banner.is_some(),
            banner_show_retry: banner.is_some_and(|b| b.show_retry),
            banner_has_quarantine: banner.is_some_and(|b| !b.quarantined_monitor_ids.is_empty()),
            monitor_state_hash,
        }
    }
}

/// Cached [`PanelLayout`] paired with the cached visible monitor index list so
/// `WM_MOUSEMOVE`, `WM_LBUTTONDOWN`, and `render_panel` avoid per-event `MonitorInfo`
/// cloning and redundant layout recomputation.
#[derive(Debug, Default)]
pub struct PanelLayoutCache {
    key: Option<PanelLayoutKey>,
    dirty: bool,
    visible_indices: Vec<usize>,
    layout: Option<PanelLayout>,
    #[cfg(test)]
    recompute_count: usize,
}

impl PanelLayoutCache {
    pub fn new() -> Self {
        Self {
            key: None,
            dirty: true,
            visible_indices: Vec::new(),
            layout: None,
            #[cfg(test)]
            recompute_count: 0,
        }
    }

    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    pub fn cached(&self) -> Option<(&[usize], &PanelLayout)> {
        if self.dirty {
            return None;
        }
        self.layout
            .as_ref()
            .map(|layout| (self.visible_indices.as_slice(), layout))
    }

    #[cfg(test)]
    pub fn get_or_compute(
        &mut self,
        width: f32,
        monitors: &[MonitorInfo],
        expanded_features: &HashSet<String>,
        settings: &AppSettings,
        lid_closed: bool,
        banner: Option<&PanelBanner>,
    ) -> (&[usize], &PanelLayout) {
        self.get_or_compute_with_options(
            width,
            monitors,
            expanded_features,
            settings,
            lid_closed,
            banner,
            1.0,
            None,
            0.0,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn get_or_compute_with_options(
        &mut self,
        width: f32,
        monitors: &[MonitorInfo],
        expanded_features: &HashSet<String>,
        settings: &AppSettings,
        lid_closed: bool,
        banner: Option<&PanelBanner>,
        text_scale: f32,
        max_height: Option<f32>,
        scroll_y: f32,
        is_rtl: bool,
    ) -> (&[usize], &PanelLayout) {
        let next_key = PanelLayoutKey::from_inputs(
            width,
            text_scale,
            max_height,
            scroll_y,
            is_rtl,
            monitors,
            expanded_features,
            settings,
            lid_closed,
            banner,
        );
        if self.dirty || self.layout.is_none() || self.key != Some(next_key) {
            self.visible_indices.clear();
            for (i, m) in monitors.iter().enumerate() {
                if settings
                    .hidden_displays
                    .iter()
                    .any(|k| k == &m.key || k == &m.id)
                {
                    continue;
                }
                if settings.hide_closed_lid && lid_closed && m.is_internal {
                    continue;
                }
                self.visible_indices.push(i);
            }
            let layout = PanelLayout::compute_for_indices_with_options(
                width,
                monitors,
                &self.visible_indices,
                expanded_features,
                settings,
                banner,
                text_scale,
                max_height,
                scroll_y,
                is_rtl,
            );
            self.layout = Some(layout);
            self.key = Some(next_key);
            self.dirty = false;
            #[cfg(test)]
            {
                self.recompute_count += 1;
            }
        }
        (
            &self.visible_indices,
            self.layout.as_ref().expect("just populated"),
        )
    }
}

pub struct PanelRenderState<'a> {
    pub monitors: &'a [MonitorInfo],
    pub visible_indices: Option<&'a [usize]>,
    pub settings: &'a AppSettings,
    pub worker_status: WorkerStatus,
    pub expanded_features: &'a HashSet<String>,
    pub hovered: &'a PanelHit,
    pub pressed: &'a PanelHit,
    pub focused: &'a PanelHit,
    pub keyboard_focus_visible: bool,
    pub tooltip_dismissed_for: Option<&'a PanelHit>,
    pub active_slider: Option<(&'a str, SliderKind)>,
    pub backdrop_transparent: bool,
    pub rounded_clip: bool,
    pub banner: Option<&'a PanelBanner>,
    pub strings: &'a PanelStrings,
}

#[derive(Debug, Clone, Copy)]
pub struct UpdateViewState<'a> {
    pub app_version: &'a str,
    pub storage_path: &'a str,
    pub status_text: &'a str,
    pub button_label: &'a str,
    pub progress: Option<u8>,
    pub action_enabled: bool,
}

impl Default for UpdateViewState<'static> {
    fn default() -> Self {
        Self {
            app_version: "0.1.0",
            storage_path: "",
            status_text: "Up to date",
            button_label: "Check for updates",
            progress: None,
            action_enabled: true,
        }
    }
}

pub struct SettingsRenderState<'a> {
    pub settings: &'a AppSettings,
    pub monitors: &'a [MonitorInfo],
    pub active_tab: SettingsTab,
    pub self_mem: MemoryStats,
    pub worker_mem: Option<MemoryStats>,
    pub worker_status: WorkerStatus,
    pub current_lux: Option<f64>,
    pub current_sensor_error: Option<&'a SensorError>,
    pub hovered: SettingsHit,
    pub pressed: SettingsHit,
    pub focused: SettingsHit,
    pub keyboard_focus_visible: bool,
    pub backdrop_transparent: bool,
    pub update: UpdateViewState<'a>,
    pub report_status: Option<&'a str>,
    pub settings_warning: Option<&'a str>,
    pub capturing_hotkey: Option<usize>,
    pub pending_hotkey_draft: Option<&'a HotkeyBinding>,
    pub hotkey_statuses: &'a [HotkeyRegStatus],
    pub dragging_monitor: Option<usize>,
    pub drag_insert_index: Option<usize>,
    pub strings: &'a PanelStrings,
}

/// Per-render-target cache of `ID2D1SolidColorBrush` instances keyed by RGBA bit pattern.
///
/// Direct2D solid-color brushes are device-dependent and bound strictly to the render target
/// that created them; callers must clear or drop the cache whenever its render target is
/// dropped, recreated, or released on idle.
#[derive(Default)]
pub struct BrushCache {
    brushes: HashMap<[u32; 4], ID2D1SolidColorBrush>,
}

impl BrushCache {
    pub fn new() -> Self {
        Self {
            brushes: HashMap::new(),
        }
    }

    pub fn clear(&mut self) {
        self.brushes.clear();
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.brushes.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.brushes.is_empty()
    }

    #[inline]
    fn color_key(color: D2D1_COLOR_F) -> [u32; 4] {
        [
            color.r.to_bits(),
            color.g.to_bits(),
            color.b.to_bits(),
            color.a.to_bits(),
        ]
    }

    pub fn get(
        &mut self,
        rt: &ID2D1RenderTarget,
        color: D2D1_COLOR_F,
    ) -> Option<ID2D1SolidColorBrush> {
        let key = Self::color_key(color);
        if let Some(existing) = self.brushes.get(&key) {
            return Some(existing.clone());
        }
        let created = unsafe { rt.CreateSolidColorBrush(&color, None) }.ok()?;
        self.brushes.insert(key, created.clone());
        Some(created)
    }
}

pub struct RenderResources {
    pub d2d_factory: ID2D1Factory,
    pub dwrite_factory: IDWriteFactory,
    pub text_scale: f32,
    pub locale: String,
    pub is_rtl: bool,
    pub round_stroke: ID2D1StrokeStyle,
    pub icon_refresh_arc: ID2D1PathGeometry,
    pub icon_contrast_half: ID2D1PathGeometry,
    pub icon_volume_body: ID2D1PathGeometry,
    pub icon_power_arc: ID2D1PathGeometry,
    utf16_buf: RefCell<Vec<u16>>,
    pub fmt_title: IDWriteTextFormat,
    pub fmt_section_title: IDWriteTextFormat,
    pub fmt_monitor_name: IDWriteTextFormat,
    pub fmt_value: IDWriteTextFormat,
    pub fmt_value_small: IDWriteTextFormat,
    pub fmt_badge: IDWriteTextFormat,
    pub fmt_body: IDWriteTextFormat,
    pub fmt_body_semibold: IDWriteTextFormat,
    pub fmt_button: IDWriteTextFormat,
    pub fmt_pill: IDWriteTextFormat,
    pub fmt_overlay_val: IDWriteTextFormat,
    pub fmt_overlay_val_center: IDWriteTextFormat,
    pub fmt_caption: IDWriteTextFormat,
}

unsafe fn build_unit_arc_geometry(
    factory: &ID2D1Factory,
    start_deg: f32,
    sweep_deg: f32,
    segs: usize,
) -> windows::core::Result<ID2D1PathGeometry> {
    unsafe {
        let path = factory.CreatePathGeometry()?;
        let sink = path.Open()?;
        for i in 0..=segs {
            let ang = (start_deg + sweep_deg * (i as f32 / segs as f32)).to_radians();
            let pt = D2D_POINT_2F {
                x: ang.cos(),
                y: ang.sin(),
            };
            if i == 0 {
                sink.BeginFigure(pt, D2D1_FIGURE_BEGIN_HOLLOW);
            } else {
                sink.AddLine(pt);
            }
        }
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        sink.Close()?;
        Ok(path)
    }
}

unsafe fn build_unit_contrast_half_geometry(
    factory: &ID2D1Factory,
) -> windows::core::Result<ID2D1PathGeometry> {
    unsafe {
        let path = factory.CreatePathGeometry()?;
        let sink = path.Open()?;
        let k = 0.552_284_8f32;
        sink.BeginFigure(D2D_POINT_2F { x: 0.0, y: -1.0 }, D2D1_FIGURE_BEGIN_FILLED);
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: D2D_POINT_2F { x: k, y: -1.0 },
            point2: D2D_POINT_2F { x: 1.0, y: -k },
            point3: D2D_POINT_2F { x: 1.0, y: 0.0 },
        });
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: D2D_POINT_2F { x: 1.0, y: k },
            point2: D2D_POINT_2F { x: k, y: 1.0 },
            point3: D2D_POINT_2F { x: 0.0, y: 1.0 },
        });
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()?;
        Ok(path)
    }
}

unsafe fn build_unit_volume_body_geometry(
    factory: &ID2D1Factory,
) -> windows::core::Result<ID2D1PathGeometry> {
    unsafe {
        let path = factory.CreatePathGeometry()?;
        let sink = path.Open()?;
        sink.BeginFigure(
            D2D_POINT_2F { x: -0.78, y: -0.32 },
            D2D1_FIGURE_BEGIN_FILLED,
        );
        sink.AddLine(D2D_POINT_2F { x: -0.38, y: -0.32 });
        sink.AddLine(D2D_POINT_2F { x: 0.08, y: -0.72 });
        sink.AddLine(D2D_POINT_2F { x: 0.08, y: 0.72 });
        sink.AddLine(D2D_POINT_2F { x: -0.38, y: 0.32 });
        sink.AddLine(D2D_POINT_2F { x: -0.78, y: 0.32 });
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()?;
        Ok(path)
    }
}

struct TextFormatBundle {
    fmt_title: IDWriteTextFormat,
    fmt_section_title: IDWriteTextFormat,
    fmt_monitor_name: IDWriteTextFormat,
    fmt_value: IDWriteTextFormat,
    fmt_value_small: IDWriteTextFormat,
    fmt_badge: IDWriteTextFormat,
    fmt_body: IDWriteTextFormat,
    fmt_body_semibold: IDWriteTextFormat,
    fmt_button: IDWriteTextFormat,
    fmt_pill: IDWriteTextFormat,
    fmt_overlay_val: IDWriteTextFormat,
    fmt_overlay_val_center: IDWriteTextFormat,
    fmt_caption: IDWriteTextFormat,
}

fn build_text_format_bundle(
    dwrite_factory: &IDWriteFactory,
    text_scale: f32,
    locale: &str,
    is_rtl: bool,
) -> windows::core::Result<TextFormatBundle> {
    let ts = text_scale.clamp(1.0, 2.25);
    let bcp47 = normalize_bcp47_locale(locale);
    let mut locale_utf16: Vec<u16> = bcp47.encode_utf16().collect();
    locale_utf16.push(0);
    let locale_w = PCWSTR(locale_utf16.as_ptr());

    let fmt_title = make_text_format(
        dwrite_factory,
        w!("Segoe UI Variable Small"),
        DWRITE_FONT_WEIGHT_LIGHT,
        13.0 * ts,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        locale_w,
        is_rtl,
        DWRITE_WORD_WRAPPING_NO_WRAP,
    )
    .or_else(|_| {
        make_text_format(
            dwrite_factory,
            w!("Segoe UI"),
            DWRITE_FONT_WEIGHT_REGULAR,
            13.0 * ts,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            locale_w,
            is_rtl,
            DWRITE_WORD_WRAPPING_NO_WRAP,
        )
    })?;

    let fmt_section_title = make_text_format(
        dwrite_factory,
        w!("Segoe UI Variable Display"),
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        20.0 * ts,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        locale_w,
        is_rtl,
        DWRITE_WORD_WRAPPING_NO_WRAP,
    )
    .or_else(|_| {
        make_text_format(
            dwrite_factory,
            w!("Segoe UI"),
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            20.0 * ts,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            locale_w,
            is_rtl,
            DWRITE_WORD_WRAPPING_NO_WRAP,
        )
    })?;

    let fmt_monitor_name = make_text_format(
        dwrite_factory,
        w!("Segoe UI Variable Text"),
        DWRITE_FONT_WEIGHT_NORMAL,
        14.5 * ts,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        locale_w,
        is_rtl,
        DWRITE_WORD_WRAPPING_EMERGENCY_BREAK,
    )?;

    let fmt_value = make_text_format(
        dwrite_factory,
        w!("Segoe UI Variable Text"),
        DWRITE_FONT_WEIGHT_NORMAL,
        22.0 * ts,
        DWRITE_TEXT_ALIGNMENT_CENTER,
        locale_w,
        is_rtl,
        DWRITE_WORD_WRAPPING_NO_WRAP,
    )?;

    let fmt_value_small = make_text_format(
        dwrite_factory,
        w!("Segoe UI Variable Text"),
        DWRITE_FONT_WEIGHT_NORMAL,
        14.5 * ts,
        DWRITE_TEXT_ALIGNMENT_CENTER,
        locale_w,
        is_rtl,
        DWRITE_WORD_WRAPPING_NO_WRAP,
    )?;

    let fmt_badge = make_text_format(
        dwrite_factory,
        w!("Segoe UI Variable Small"),
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        9.5 * ts,
        DWRITE_TEXT_ALIGNMENT_CENTER,
        locale_w,
        is_rtl,
        DWRITE_WORD_WRAPPING_NO_WRAP,
    )?;

    let fmt_body = make_text_format(
        dwrite_factory,
        w!("Segoe UI Variable Text"),
        DWRITE_FONT_WEIGHT_NORMAL,
        13.0 * ts,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        locale_w,
        is_rtl,
        DWRITE_WORD_WRAPPING_WRAP,
    )?;

    let fmt_body_semibold = make_text_format(
        dwrite_factory,
        w!("Segoe UI Variable Text"),
        DWRITE_FONT_WEIGHT_SEMI_BOLD,
        13.0 * ts,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        locale_w,
        is_rtl,
        DWRITE_WORD_WRAPPING_WRAP,
    )?;

    let fmt_button = make_text_format(
        dwrite_factory,
        w!("Segoe UI Variable Text"),
        DWRITE_FONT_WEIGHT_MEDIUM,
        12.0 * ts,
        DWRITE_TEXT_ALIGNMENT_CENTER,
        locale_w,
        is_rtl,
        DWRITE_WORD_WRAPPING_NO_WRAP,
    )?;

    let fmt_pill = make_text_format(
        dwrite_factory,
        w!("Segoe UI Variable Small"),
        DWRITE_FONT_WEIGHT_MEDIUM,
        11.0 * ts,
        DWRITE_TEXT_ALIGNMENT_CENTER,
        locale_w,
        is_rtl,
        DWRITE_WORD_WRAPPING_NO_WRAP,
    )?;

    let fmt_overlay_val = make_text_format(
        dwrite_factory,
        w!("Segoe UI Variable Text"),
        DWRITE_FONT_WEIGHT_NORMAL,
        13.0 * ts,
        DWRITE_TEXT_ALIGNMENT_TRAILING,
        locale_w,
        is_rtl,
        DWRITE_WORD_WRAPPING_NO_WRAP,
    )?;

    let fmt_overlay_val_center = make_text_format(
        dwrite_factory,
        w!("Segoe UI Variable Text"),
        DWRITE_FONT_WEIGHT_NORMAL,
        13.0 * ts,
        DWRITE_TEXT_ALIGNMENT_CENTER,
        locale_w,
        is_rtl,
        DWRITE_WORD_WRAPPING_NO_WRAP,
    )?;

    let fmt_caption = make_text_format(
        dwrite_factory,
        w!("Segoe UI Variable Small"),
        DWRITE_FONT_WEIGHT_NORMAL,
        11.5 * ts,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        locale_w,
        is_rtl,
        DWRITE_WORD_WRAPPING_EMERGENCY_BREAK,
    )?;

    Ok(TextFormatBundle {
        fmt_title,
        fmt_section_title,
        fmt_monitor_name,
        fmt_value,
        fmt_value_small,
        fmt_badge,
        fmt_body,
        fmt_body_semibold,
        fmt_button,
        fmt_pill,
        fmt_overlay_val,
        fmt_overlay_val_center,
        fmt_caption,
    })
}

impl RenderResources {
    pub fn new() -> windows::core::Result<Self> {
        Self::new_with_options(1.0, "en", false)
    }

    pub fn new_with_options(
        text_scale: f32,
        locale: &str,
        is_rtl: bool,
    ) -> windows::core::Result<Self> {
        unsafe {
            let d2d_factory: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite_factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

            let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                ..Default::default()
            };
            let round_stroke = d2d_factory.CreateStrokeStyle(&stroke_props, None)?;
            let icon_refresh_arc = build_unit_arc_geometry(&d2d_factory, 25.0, 290.0, 20)?;
            let icon_contrast_half = build_unit_contrast_half_geometry(&d2d_factory)?;
            let icon_volume_body = build_unit_volume_body_geometry(&d2d_factory)?;
            let icon_power_arc = build_unit_arc_geometry(&d2d_factory, -55.0, 290.0, 18)?;

            let ts = text_scale.clamp(1.0, 2.25);
            let norm_locale = normalize_bcp47_locale(locale);
            let fmts = build_text_format_bundle(&dwrite_factory, ts, &norm_locale, is_rtl)?;

            Ok(Self {
                d2d_factory,
                dwrite_factory,
                text_scale: ts,
                locale: norm_locale,
                is_rtl,
                round_stroke,
                icon_refresh_arc,
                icon_contrast_half,
                icon_volume_body,
                icon_power_arc,
                utf16_buf: RefCell::new(Vec::with_capacity(128)),
                fmt_title: fmts.fmt_title,
                fmt_section_title: fmts.fmt_section_title,
                fmt_monitor_name: fmts.fmt_monitor_name,
                fmt_value: fmts.fmt_value,
                fmt_value_small: fmts.fmt_value_small,
                fmt_badge: fmts.fmt_badge,
                fmt_body: fmts.fmt_body,
                fmt_body_semibold: fmts.fmt_body_semibold,
                fmt_button: fmts.fmt_button,
                fmt_pill: fmts.fmt_pill,
                fmt_overlay_val: fmts.fmt_overlay_val,
                fmt_overlay_val_center: fmts.fmt_overlay_val_center,
                fmt_caption: fmts.fmt_caption,
            })
        }
    }

    pub fn rebuild_text_formats(
        &mut self,
        text_scale: f32,
        locale: &str,
        is_rtl: bool,
    ) -> windows::core::Result<()> {
        let ts = text_scale.clamp(1.0, 2.25);
        let norm_locale = normalize_bcp47_locale(locale);
        if (self.text_scale - ts).abs() < 1e-4
            && self.locale == norm_locale
            && self.is_rtl == is_rtl
        {
            return Ok(());
        }
        let fmts = build_text_format_bundle(&self.dwrite_factory, ts, &norm_locale, is_rtl)?;
        self.text_scale = ts;
        self.locale = norm_locale;
        self.is_rtl = is_rtl;
        self.fmt_title = fmts.fmt_title;
        self.fmt_section_title = fmts.fmt_section_title;
        self.fmt_monitor_name = fmts.fmt_monitor_name;
        self.fmt_value = fmts.fmt_value;
        self.fmt_value_small = fmts.fmt_value_small;
        self.fmt_badge = fmts.fmt_badge;
        self.fmt_body = fmts.fmt_body;
        self.fmt_body_semibold = fmts.fmt_body_semibold;
        self.fmt_button = fmts.fmt_button;
        self.fmt_pill = fmts.fmt_pill;
        self.fmt_overlay_val = fmts.fmt_overlay_val;
        self.fmt_overlay_val_center = fmts.fmt_overlay_val_center;
        self.fmt_caption = fmts.fmt_caption;
        Ok(())
    }
}

fn monitor_display_name<'a>(m: &'a MonitorInfo, settings: &'a AppSettings) -> &'a str {
    if let Some(custom) = settings
        .custom_names
        .get(&m.key)
        .or_else(|| settings.custom_names.get(&m.id))
        && !custom.trim().is_empty()
    {
        return custom.as_str();
    }
    m.name.as_str()
}

fn monitor_badge_text(m: &MonitorInfo, settings: &AppSettings) -> &'static str {
    if m.is_hdr {
        "HDR"
    } else if uses_gamma_slider(m, settings) {
        "GAMMA"
    } else {
        match m.monitor_type {
            MonitorType::DdcCi => "DDC/CI",
            MonitorType::Wmi => "WMI",
            MonitorType::Hdr => "HDR",
            MonitorType::Simulated => "SIM",
        }
    }
}

pub fn is_monitor_locked(m: &MonitorInfo, settings: &AppSettings) -> bool {
    let routed_to_sdr = settings
        .sdr_as_main_slider
        .iter()
        .any(|k| k == &m.key || k == &m.id);
    let routed_to_gamma = settings
        .gamma_as_main_slider
        .iter()
        .any(|k| k == &m.key || k == &m.id);
    if routed_to_sdr || routed_to_gamma {
        return false;
    }
    m.disabled
        || settings
            .disabled_ddc_displays
            .iter()
            .any(|k| k == &m.key || k == &m.id)
}

pub fn draw_brightness_panel(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    state: &PanelRenderState<'_>,
    layout: &PanelLayout,
) {
    unsafe {
        let clear = if state.backdrop_transparent || state.rounded_clip {
            D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }
        } else {
            palette.window_bg_solid
        };
        rt.Clear(Some(&clear));

        let full_rect = rect(0.0, 0.0, layout.width, layout.height);
        let radius = if state.rounded_clip {
            PANEL_RADIUS
        } else {
            0.0
        };

        let bg_color = if state.backdrop_transparent {
            palette.window_bg_backdrop
        } else {
            palette.window_bg_solid
        };
        let bg_brush = match brushes.get(rt, bg_color) {
            Some(b) => b,
            None => return,
        };

        if radius > 0.0 {
            let rr = D2D1_ROUNDED_RECT {
                rect: full_rect,
                radiusX: radius,
                radiusY: radius,
            };
            rt.FillRoundedRectangle(&rr, &bg_brush);
        } else {
            rt.FillRectangle(&full_rect, &bg_brush);
        }

        // Win11 bottom footer surface
        let footer_color = if state.backdrop_transparent {
            palette.footer_bg_backdrop
        } else {
            palette.footer_bg_solid
        };
        if let Some(footer_brush) = brushes.get(rt, footer_color) {
            if radius > 0.0 {
                let footer_rr = D2D1_ROUNDED_RECT {
                    rect: layout.footer_rect,
                    radiusX: radius,
                    radiusY: radius,
                };
                rt.FillRoundedRectangle(&footer_rr, &footer_brush);
                let top_patch = rect(
                    0.0,
                    layout.footer_rect.top,
                    layout.width,
                    layout.footer_rect.top + radius + 1.0,
                );
                rt.FillRectangle(&top_patch, &footer_brush);
            } else {
                rt.FillRectangle(&layout.footer_rect, &footer_brush);
            }
        }

        // Footer top divider
        if let Some(div_brush) = brushes.get(rt, palette.divider) {
            rt.DrawLine(
                D2D_POINT_2F {
                    x: 0.0,
                    y: layout.footer_rect.top + 0.5,
                },
                D2D_POINT_2F {
                    x: layout.width,
                    y: layout.footer_rect.top + 0.5,
                },
                &div_brush,
                1.0,
                None,
            );
        }

        if layout.max_scroll > 0.0 {
            rt.PushAxisAlignedClip(&layout.viewport, D2D1_ANTIALIAS_MODE_ALIASED);
        }

        if let (Some(banner), Some(br)) = (state.banner, layout.banner_rect) {
            draw_panel_banner(rt, res, brushes, palette, state, layout, banner, br);
        }

        if layout.rows.is_empty() {
            draw_empty_state(
                rt,
                res,
                brushes,
                palette,
                state.hovered,
                state.pressed,
                state.strings,
                layout,
            );
        } else {
            for (row_idx, row) in layout.rows.iter().enumerate() {
                let monitor = state
                    .visible_indices
                    .and_then(|indices| indices.get(row_idx).copied())
                    .and_then(|mon_idx| state.monitors.get(mon_idx))
                    .filter(|m| m.id == row.monitor_id)
                    .or_else(|| state.monitors.iter().find(|m| m.id == row.monitor_id));
                if let Some(m) = monitor {
                    draw_monitor_row(rt, res, brushes, palette, state, row, m, layout.compact);
                }
            }
        }

        // Keyboard focus ring for scrollable controls (clipped to viewport when scrolling)
        if state.keyboard_focus_visible
            && *state.focused != PanelHit::None
            && !state.focused.is_footer_button()
            && let Some((_, focus_rect)) = layout
                .focus_order()
                .into_iter()
                .find(|(hit, _)| hit == state.focused)
        {
            draw_focus_ring(rt, brushes, palette, focus_rect, 5.0);
        }

        if layout.max_scroll > 0.0 {
            rt.PopAxisAlignedClip();
            draw_scrollbar(
                rt,
                brushes,
                palette,
                layout.viewport,
                layout.scroll_y,
                layout.max_scroll,
                layout.is_rtl,
            );
        }

        // Footer status dot + title
        let status_color = match state.worker_status {
            WorkerStatus::Live => palette.status_ok,
            WorkerStatus::Mock => palette.status_warn,
            WorkerStatus::Connecting => palette.text_muted,
            WorkerStatus::Disconnected => palette.status_err,
        };
        if let Some(dot_brush) = brushes.get(rt, status_color) {
            let dot = D2D1_ELLIPSE {
                point: layout.footer_dot_center,
                radiusX: 3.5,
                radiusY: 3.5,
            };
            if state.worker_status == WorkerStatus::Connecting {
                rt.DrawEllipse(&dot, &dot_brush, 1.5, None);
            } else {
                rt.FillEllipse(&dot, &dot_brush);
            }
        }

        let title_label = panel_footer_title(state.worker_status, state.strings);
        if let Some(text_brush) = brushes.get(rt, palette.text_secondary) {
            draw_text(
                rt,
                res,
                &title_label,
                &res.fmt_title,
                &layout.footer_title_rect,
                &text_brush,
            );
        }

        // Footer action buttons: Power, Link, Refresh, Settings
        draw_icon_button(
            rt,
            res,
            brushes,
            palette,
            layout.power_btn,
            *state.hovered == PanelHit::FooterPowerButton,
            *state.pressed == PanelHit::FooterPowerButton,
            IconKind::Power,
        );
        draw_icon_button(
            rt,
            res,
            brushes,
            palette,
            layout.link_btn,
            *state.hovered == PanelHit::LinkButton,
            state.settings.linked_levels || *state.pressed == PanelHit::LinkButton,
            link_icon_kind(state.settings.linked_levels),
        );
        draw_icon_button(
            rt,
            res,
            brushes,
            palette,
            layout.refresh_btn,
            *state.hovered == PanelHit::RefreshButton,
            *state.pressed == PanelHit::RefreshButton,
            IconKind::Refresh,
        );
        draw_icon_button(
            rt,
            res,
            brushes,
            palette,
            layout.settings_btn,
            *state.hovered == PanelHit::SettingsButton,
            *state.pressed == PanelHit::SettingsButton,
            IconKind::Settings,
        );

        // Keyboard focus ring for pinned footer controls (unclipped above footer bar)
        if state.keyboard_focus_visible
            && state.focused.is_footer_button()
            && let Some((_, focus_rect)) = layout
                .focus_order()
                .into_iter()
                .find(|(hit, _)| hit == state.focused)
        {
            draw_focus_ring(rt, brushes, palette, focus_rect, 5.0);
        }

        // Hover or keyboard-focus tooltip for footer icon buttons (Escape-dismissible)
        if let Some((target, text)) = resolve_active_footer_tooltip(
            state.hovered,
            state.focused,
            state.keyboard_focus_visible,
            state.tooltip_dismissed_for,
            state.strings,
        ) && let Some(tip_rect) = layout.footer_tooltip_rect(&target, text)
        {
            draw_tooltip(rt, res, brushes, palette, tip_rect, text);
        }

        // Outer hairline border
        if let Some(border_brush) = brushes.get(rt, palette.border_hairline) {
            let inset = rect(0.5, 0.5, layout.width - 0.5, layout.height - 0.5);
            if radius > 0.0 {
                let rr = D2D1_ROUNDED_RECT {
                    rect: inset,
                    radiusX: radius,
                    radiusY: radius,
                };
                rt.DrawRoundedRectangle(&rr, &border_brush, 1.0, None);
            } else {
                rt.DrawRectangle(&inset, &border_brush, 1.0, None);
            }
        }
    }
}

fn draw_tooltip(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    tip_rect: D2D_RECT_F,
    text: &str,
) {
    unsafe {
        let rr = D2D1_ROUNDED_RECT {
            rect: tip_rect,
            radiusX: 4.0,
            radiusY: 4.0,
        };
        if let Some(bg) = brushes.get(rt, palette.tooltip_bg) {
            rt.FillRoundedRectangle(&rr, &bg);
        }
        if let Some(border) = brushes.get(rt, palette.border_hairline) {
            rt.DrawRoundedRectangle(&rr, &border, 1.0, None);
        }
        if let Some(fg) = brushes.get(rt, palette.text_primary) {
            let _ = res.fmt_badge.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            draw_text(rt, res, text, &res.fmt_badge, &tip_rect, &fg);
        }
    }
}

/// Draws a high-contrast two-tone outer/inner keyboard focus outline around `r`.
fn draw_focus_ring(
    rt: &ID2D1RenderTarget,
    brushes: &mut BrushCache,
    palette: &Palette,
    r: D2D_RECT_F,
    radius: f32,
) {
    unsafe {
        let inner = D2D1_ROUNDED_RECT {
            rect: rect(r.left - 1.0, r.top - 1.0, r.right + 1.0, r.bottom + 1.0),
            radiusX: radius + 1.0,
            radiusY: radius + 1.0,
        };
        let outer = D2D1_ROUNDED_RECT {
            rect: rect(r.left - 2.5, r.top - 2.5, r.right + 2.5, r.bottom + 2.5),
            radiusX: radius + 2.0,
            radiusY: radius + 2.0,
        };
        if let Some(inner_b) = brushes.get(rt, palette.window_bg_solid) {
            rt.DrawRoundedRectangle(&inner, &inner_b, 1.25, None);
        }
        if let Some(outer_b) = brushes.get(rt, palette.text_primary) {
            rt.DrawRoundedRectangle(&outer, &outer_b, 2.0, None);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_panel_banner(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    state: &PanelRenderState<'_>,
    layout: &PanelLayout,
    banner: &PanelBanner,
    br: D2D_RECT_F,
) {
    unsafe {
        let (accent, border) = match banner.severity {
            BannerSeverity::Warning => (palette.status_warn, palette.status_warn_border),
            BannerSeverity::Error => (palette.status_err, palette.status_err_border),
        };
        let fill = D2D1_COLOR_F {
            r: accent.r,
            g: accent.g,
            b: accent.b,
            a: 0.14,
        };
        let rr = D2D1_ROUNDED_RECT {
            rect: br,
            radiusX: 6.0,
            radiusY: 6.0,
        };
        if let Some(bg_brush) = brushes.get(rt, fill) {
            rt.FillRoundedRectangle(&rr, &bg_brush);
        }
        if let Some(border_brush) = brushes.get(rt, border) {
            rt.DrawRoundedRectangle(&rr, &border_brush, 1.0, None);
        }
        if let Some(text_brush) = brushes.get(rt, palette.text_primary) {
            let msg_rect = layout.banner_msg_rect.unwrap_or_else(|| {
                rect(
                    br.left + 8.0,
                    br.top + 6.0,
                    br.right - 8.0,
                    br.bottom - 30.0,
                )
            });
            draw_text(
                rt,
                res,
                &banner.message,
                &res.fmt_caption,
                &msg_rect,
                &text_brush,
            );
        }
        if let Some(r) = layout.banner_retry_rect {
            draw_segment_button_ex(
                rt,
                res,
                brushes,
                palette,
                r,
                &state.strings.retry,
                false,
                *state.hovered == PanelHit::BannerRetry,
                *state.pressed == PanelHit::BannerRetry,
            );
        }
        if let Some(r) = layout.banner_reenable_rect {
            draw_segment_button_ex(
                rt,
                res,
                brushes,
                palette,
                r,
                &state.strings.reenable_ddc_label,
                true,
                *state.hovered == PanelHit::BannerReenableDdc,
                *state.pressed == PanelHit::BannerReenableDdc,
            );
        }
        if let Some(r) = layout.banner_dismiss_rect {
            draw_segment_button_ex(
                rt,
                res,
                brushes,
                palette,
                r,
                &state.strings.dismiss_label,
                false,
                *state.hovered == PanelHit::BannerDismiss,
                *state.pressed == PanelHit::BannerDismiss,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_empty_state(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    hovered: &PanelHit,
    pressed: &PanelHit,
    strings: &PanelStrings,
    layout: &PanelLayout,
) {
    let reason = layout
        .empty_reason
        .unwrap_or(EmptyDisplayReason::NoDisplays);
    let empty_base = layout
        .banner_rect
        .map(|b| b.bottom + 10.0)
        .unwrap_or(PANEL_PAD_TOP - layout.scroll_y);
    let ts = res.text_scale.clamp(1.0, 2.25);
    unsafe {
        if let Some(muted_brush) = brushes.get(rt, palette.text_muted) {
            draw_vector_icon(
                rt,
                res,
                D2D_POINT_2F {
                    x: layout.width * 0.5,
                    y: empty_base + 14.0,
                },
                10.0,
                IconKind::Monitor,
                &muted_brush,
            );
        }

        let primary_msg = match reason {
            EmptyDisplayReason::NoDisplays => strings.no_monitors.as_ref(),
            EmptyDisplayReason::NoCompatibleDisplays => strings.no_compatible_displays.as_ref(),
            EmptyDisplayReason::AllDisplaysHidden => strings.empty_all_hidden.as_ref(),
        };
        let msg_h = (44.0 * ts).round();
        if let Some(text_brush) = brushes.get(rt, palette.text_secondary) {
            let msg_rect = rect(
                20.0,
                empty_base + 28.0,
                layout.width - 20.0,
                empty_base + 28.0 + msg_h,
            );
            let _ = res.fmt_body.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            draw_text(rt, res, primary_msg, &res.fmt_body, &msg_rect, &text_brush);
            let _ = res.fmt_body.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
        }

        if reason == EmptyDisplayReason::NoCompatibleDisplays
            && let Some(muted_brush) = brushes.get(rt, palette.text_muted)
        {
            let hint_top = empty_base + 30.0 + msg_h;
            let hint_h = (44.0 * ts).round();
            let hint_rect = rect(20.0, hint_top, layout.width - 20.0, hint_top + hint_h);
            let _ = res
                .fmt_caption
                .SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            draw_text(
                rt,
                res,
                &strings.empty_ddc_osd_hint,
                &res.fmt_caption,
                &hint_rect,
                &muted_brush,
            );
            let _ = res
                .fmt_caption
                .SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
        }

        if let Some(settings_rect) = layout.empty_settings_rect {
            draw_segment_button_ex(
                rt,
                res,
                brushes,
                palette,
                settings_rect,
                &strings.empty_open_settings_label,
                true,
                *hovered == PanelHit::EmptyOpenSettings,
                *pressed == PanelHit::EmptyOpenSettings,
            );
        }

        if let Some(btn_rect) = layout.empty_retry_rect {
            draw_segment_button_ex(
                rt,
                res,
                brushes,
                palette,
                btn_rect,
                &strings.retry,
                false,
                *hovered == PanelHit::RetryButton,
                *pressed == PanelHit::RetryButton,
            );
        }

        if let Some(link_rect) = layout.empty_troubleshoot_rect {
            draw_link_button(
                rt,
                res,
                brushes,
                palette,
                link_rect,
                &strings.troubleshooting_link_label,
                *hovered == PanelHit::TroubleshootingLink,
                true,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_monitor_row(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    state: &PanelRenderState<'_>,
    row: &MonitorRowLayout,
    monitor: &MonitorInfo,
    compact: bool,
) {
    unsafe {
        let locked = is_monitor_locked(monitor, state.settings);
        let alpha = if locked { 0.35 } else { 1.0 };

        let text_brush = match brushes.get(rt, with_alpha(palette.text_primary, alpha)) {
            Some(b) => b,
            None => return,
        };
        let secondary_brush = match brushes.get(rt, with_alpha(palette.text_secondary, alpha)) {
            Some(b) => b,
            None => return,
        };
        let muted_brush = match brushes.get(rt, palette.text_muted) {
            Some(b) => b,
            None => return,
        };

        // Monitor icon
        let icon = if monitor.is_internal || monitor.monitor_type == MonitorType::Wmi {
            IconKind::Laptop
        } else {
            IconKind::Monitor
        };
        draw_vector_icon(rt, res, row.icon_center, 8.5, icon, &secondary_brush);

        // Friendly / custom display name
        let display_name = monitor_display_name(monitor, state.settings);
        draw_text(
            rt,
            res,
            display_name,
            &res.fmt_monitor_name,
            &row.name_rect,
            &text_brush,
        );

        // Type badge (DDC/CI, WMI, HDR, SIM, GAMMA)
        let badge_label = monitor_badge_text(monitor, state.settings);
        let badge_col = if monitor.is_hdr {
            palette.accent_subtle_bg
        } else {
            palette.badge_bg
        };
        if let Some(badge_bg) = brushes.get(rt, badge_col) {
            let rr = D2D1_ROUNDED_RECT {
                rect: row.badge_rect,
                radiusX: 4.0,
                radiusY: 4.0,
            };
            rt.FillRoundedRectangle(&rr, &badge_bg);
        }
        let badge_fg = if monitor.is_hdr {
            palette.accent_text
        } else {
            palette.text_muted
        };
        if let Some(bfb) = brushes.get(rt, badge_fg) {
            draw_text(rt, res, badge_label, &res.fmt_badge, &row.badge_rect, &bfb);
        }

        // Per-monitor Power / Sleep button
        if let Some(power_rect) = row.power_btn_rect {
            let hovered =
                matches!(state.hovered, PanelHit::PowerButton(id) if id == &row.monitor_id);
            let pressed =
                matches!(state.pressed, PanelHit::PowerButton(id) if id == &row.monitor_id);
            let active = !monitor.power_on || pressed;
            draw_small_icon_btn(
                rt,
                res,
                brushes,
                palette,
                power_rect,
                ButtonState { hovered, active },
                power_icon_kind(monitor.power_on),
                if active {
                    palette.status_warn
                } else {
                    palette.text_secondary
                },
            );
        }

        // Expand/collapse features chevron
        if let Some(toggle_rect) = row.features_toggle_rect {
            let hovered =
                matches!(state.hovered, PanelHit::FeaturesToggle(id) if id == &row.monitor_id);
            let pressed =
                matches!(state.pressed, PanelHit::FeaturesToggle(id) if id == &row.monitor_id);
            let expanded = state.expanded_features.contains(&monitor.id);
            draw_small_icon_btn(
                rt,
                res,
                brushes,
                palette,
                toggle_rect,
                ButtonState {
                    hovered,
                    active: pressed,
                },
                if expanded {
                    IconKind::ChevronUp
                } else {
                    IconKind::ChevronDown
                },
                palette.text_secondary,
            );
        }

        // Main Brightness slider
        let is_hover =
            matches!(state.hovered, PanelHit::BrightnessSlider(id) if id == &row.monitor_id);
        let is_drag = state
            .active_slider
            .is_some_and(|(id, kind)| id == row.monitor_id && kind == SliderKind::Brightness);
        let main_value = tt_core::effective_level(monitor, state.settings);
        draw_fluent_slider(
            rt,
            brushes,
            palette,
            &row.brightness_slider,
            main_value,
            is_hover || is_drag,
            is_drag,
            alpha,
        );

        if state.settings.show_percentage {
            let val_text = format!("{}", main_value);
            let fmt = if compact {
                &res.fmt_value_small
            } else {
                &res.fmt_value
            };
            draw_text(rt, res, &val_text, fmt, &row.value_rect, &text_brush);
        }

        // Expanded Feature Rows
        if let (Some(c_slider), Some(c_val_rect), Some(c_icon_pt)) = (
            row.contrast_slider,
            row.contrast_value_rect,
            row.contrast_icon_center,
        ) {
            draw_vector_icon(
                rt,
                res,
                c_icon_pt,
                6.2,
                IconKind::Contrast,
                &secondary_brush,
            );
            let c_hover =
                matches!(state.hovered, PanelHit::ContrastSlider(id) if id == &row.monitor_id);
            let c_drag = state
                .active_slider
                .is_some_and(|(id, kind)| id == row.monitor_id && kind == SliderKind::Contrast);
            draw_fluent_slider(
                rt,
                brushes,
                palette,
                &c_slider,
                monitor.contrast,
                c_hover || c_drag,
                c_drag,
                alpha,
            );
            if state.settings.show_percentage {
                draw_text(
                    rt,
                    res,
                    &format!("{}", monitor.contrast),
                    &res.fmt_value_small,
                    &c_val_rect,
                    &secondary_brush,
                );
            }
        }

        if let (Some(v_slider), Some(v_val_rect), Some(mute_rect)) =
            (row.volume_slider, row.volume_value_rect, row.mute_btn_rect)
        {
            let m_hover =
                matches!(state.hovered, PanelHit::MuteToggle(id) if id == &row.monitor_id);
            let m_pressed =
                matches!(state.pressed, PanelHit::MuteToggle(id) if id == &row.monitor_id);
            let icon = if monitor.muted {
                IconKind::VolumeMuted
            } else {
                IconKind::Volume
            };
            let icon_col = if monitor.muted {
                palette.status_err
            } else {
                palette.text_secondary
            };
            draw_small_icon_btn(
                rt,
                res,
                brushes,
                palette,
                mute_rect,
                ButtonState {
                    hovered: m_hover,
                    active: monitor.muted || m_pressed,
                },
                icon,
                icon_col,
            );

            let v_hover =
                matches!(state.hovered, PanelHit::VolumeSlider(id) if id == &row.monitor_id);
            let v_drag = state
                .active_slider
                .is_some_and(|(id, kind)| id == row.monitor_id && kind == SliderKind::Volume);
            let v_alpha = if monitor.muted { alpha * 0.45 } else { alpha };
            draw_fluent_slider(
                rt,
                brushes,
                palette,
                &v_slider,
                monitor.volume,
                v_hover || v_drag,
                v_drag,
                v_alpha,
            );
            if state.settings.show_percentage {
                let text = if monitor.muted {
                    "M".to_string()
                } else {
                    format!("{}", monitor.volume)
                };
                draw_text(
                    rt,
                    res,
                    &text,
                    &res.fmt_value_small,
                    &v_val_rect,
                    &secondary_brush,
                );
            }
        }

        if let (Some(s_slider), Some(s_val_rect), Some(s_icon_pt)) =
            (row.sdr_slider, row.sdr_value_rect, row.sdr_icon_center)
        {
            draw_vector_icon(rt, res, s_icon_pt, 6.2, IconKind::Sun, &secondary_brush);
            let sdr_pct = monitor
                .sdr_white_level_nits
                .map(|n| ((n - 80.0) / 4.0).clamp(0.0, 100.0).round() as u8)
                .unwrap_or(50);
            let s_hover = matches!(state.hovered, PanelHit::SdrSlider(id) if id == &row.monitor_id);
            let s_drag = state
                .active_slider
                .is_some_and(|(id, kind)| id == row.monitor_id && kind == SliderKind::Sdr);
            draw_fluent_slider(
                rt,
                brushes,
                palette,
                &s_slider,
                sdr_pct,
                s_hover || s_drag,
                s_drag,
                alpha,
            );
            let nits = percent_to_sdr_nits(sdr_pct).round() as u32;
            draw_text(
                rt,
                res,
                &format!("{nits}n"),
                &res.fmt_badge,
                &s_val_rect,
                &secondary_brush,
            );
        }

        if !row.input_pills.is_empty() {
            if let Some(lbl_r) = row.inputs_label_rect {
                draw_vector_icon(
                    rt,
                    res,
                    D2D_POINT_2F {
                        x: lbl_r.left + 11.0,
                        y: (lbl_r.top + lbl_r.bottom) * 0.5,
                    },
                    6.0,
                    IconKind::InputSource,
                    &muted_brush,
                );
            }
            for pill in &row.input_pills {
                let active = monitor.current_input == Some(pill.code);
                let hovered = matches!(
                    state.hovered,
                    PanelHit::InputButton(id, code) if id == &row.monitor_id && *code == pill.code
                );
                let pressed = matches!(
                    state.pressed,
                    PanelHit::InputButton(id, code) if id == &row.monitor_id && *code == pill.code
                );
                draw_input_pill(
                    rt,
                    res,
                    brushes,
                    palette,
                    pill.rect,
                    &pill.label,
                    ButtonState { hovered, active },
                    pressed,
                    alpha,
                );
            }
        }
    }
}

#[derive(Clone, Copy)]
struct ButtonState {
    hovered: bool,
    active: bool,
}

#[allow(clippy::too_many_arguments)]
fn draw_small_icon_btn(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    r: D2D_RECT_F,
    btn_state: ButtonState,
    icon: IconKind,
    icon_color: D2D1_COLOR_F,
) {
    let ButtonState { hovered, active } = btn_state;
    unsafe {
        let fg_color = if active {
            palette.button_active_fg
        } else if hovered {
            palette.button_hover_fg
        } else {
            icon_color
        };
        if hovered || active {
            let bg = if active {
                palette.button_active_bg
            } else {
                palette.button_hover
            };
            if let Some(b) = brushes.get(rt, bg) {
                let rr = D2D1_ROUNDED_RECT {
                    rect: r,
                    radiusX: 4.0,
                    radiusY: 4.0,
                };
                rt.FillRoundedRectangle(&rr, &b);
            }
            if active && let Some(border_b) = brushes.get(rt, fg_color) {
                let rr = D2D1_ROUNDED_RECT {
                    rect: rect(r.left + 0.5, r.top + 0.5, r.right - 0.5, r.bottom - 0.5),
                    radiusX: 4.0,
                    radiusY: 4.0,
                };
                rt.DrawRoundedRectangle(&rr, &border_b, 1.0, None);
            }
        }
        if let Some(brush) = brushes.get(rt, fg_color) {
            let cx = (r.left + r.right) * 0.5;
            let cy = (r.top + r.bottom) * 0.5;
            draw_vector_icon(rt, res, D2D_POINT_2F { x: cx, y: cy }, 5.8, icon, &brush);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_input_pill(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    r: D2D_RECT_F,
    label: &str,
    btn_state: ButtonState,
    pressed: bool,
    alpha: f32,
) {
    let ButtonState { hovered, active } = btn_state;
    unsafe {
        let rr = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: 4.0,
            radiusY: 4.0,
        };
        let bg = if pressed {
            palette.button_active_bg
        } else if active {
            palette.accent_fill
        } else if hovered {
            palette.button_hover
        } else {
            palette.pill_bg
        };
        if let Some(b) = brushes.get(rt, with_alpha(bg, bg.a * alpha)) {
            rt.FillRoundedRectangle(&rr, &b);
        }
        if !active
            && !pressed
            && let Some(border) = brushes.get(
                rt,
                with_alpha(palette.pill_border, palette.pill_border.a * alpha),
            )
        {
            rt.DrawRoundedRectangle(&rr, &border, 1.0, None);
        }
        let fg = if pressed {
            with_alpha(palette.button_active_fg, alpha)
        } else if active {
            with_alpha(palette.on_accent_fg, alpha)
        } else if hovered {
            with_alpha(palette.button_hover_fg, alpha)
        } else {
            with_alpha(palette.text_primary, alpha)
        };
        if let Some(tb) = brushes.get(rt, fg) {
            draw_text(rt, res, label, &res.fmt_pill, &r, &tb);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_fluent_slider(
    rt: &ID2D1RenderTarget,
    brushes: &mut BrushCache,
    palette: &Palette,
    slider: &SliderRect,
    value: u8,
    hovered: bool,
    dragging: bool,
    alpha: f32,
) {
    unsafe {
        let track_h = 4.0f32;
        let track_half = track_h * 0.5;
        let t = (value as f32 / 100.0).clamp(0.0, 1.0);
        let fill_x = if slider.is_rtl {
            slider.track_right - (slider.track_right - slider.track_left) * t
        } else {
            slider.track_left + (slider.track_right - slider.track_left) * t
        };

        let track_rect = rect(
            slider.track_left,
            slider.center_y - track_half,
            slider.track_right,
            slider.center_y + track_half,
        );
        if let Some(track_brush) =
            brushes.get(rt, with_alpha(palette.track_bg, palette.track_bg.a * alpha))
        {
            let rr = D2D1_ROUNDED_RECT {
                rect: track_rect,
                radiusX: track_half,
                radiusY: track_half,
            };
            rt.FillRoundedRectangle(&rr, &track_brush);
        }

        let fill_rect = if slider.is_rtl {
            rect(
                fill_x.min(slider.track_right),
                slider.center_y - track_half,
                slider.track_right,
                slider.center_y + track_half,
            )
        } else {
            rect(
                slider.track_left,
                slider.center_y - track_half,
                fill_x.max(slider.track_left),
                slider.center_y + track_half,
            )
        };
        let fill_col = if hovered {
            palette.accent_hover
        } else {
            palette.accent_fill
        };
        if let Some(fill_brush) = brushes.get(rt, with_alpha(fill_col, alpha)) {
            let rr = D2D1_ROUNDED_RECT {
                rect: fill_rect,
                radiusX: track_half,
                radiusY: track_half,
            };
            rt.FillRoundedRectangle(&rr, &fill_brush);

            if let Some(shadow_brush) = brushes.get(
                rt,
                with_alpha(palette.thumb_shadow, palette.thumb_shadow.a * alpha),
            ) {
                let outer_r = if hovered { 9.5 } else { 9.0 };
                let shadow = D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: fill_x,
                        y: slider.center_y + 0.8,
                    },
                    radiusX: outer_r + 0.5,
                    radiusY: outer_r + 0.5,
                };
                rt.FillEllipse(&shadow, &shadow_brush);
            }

            let outer_r = 9.0;
            if let Some(border_brush) = brushes.get(rt, with_alpha(palette.thumb_border, alpha)) {
                let outer = D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: fill_x,
                        y: slider.center_y,
                    },
                    radiusX: outer_r,
                    radiusY: outer_r,
                };
                rt.FillEllipse(&outer, &border_brush);
            }

            let inner_r = if dragging {
                4.2
            } else if hovered {
                6.5
            } else {
                5.0
            };
            let inner = D2D1_ELLIPSE {
                point: D2D_POINT_2F {
                    x: fill_x,
                    y: slider.center_y,
                },
                radiusX: inner_r,
                radiusY: inner_r,
            };
            rt.FillEllipse(&inner, &fill_brush);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn draw_overlay(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    monitors: &[MonitorInfo],
    settings: &AppSettings,
    width: f32,
    height: f32,
    classic: bool,
    text_scale: f32,
) {
    draw_overlay_with_rtl(
        rt, res, brushes, palette, monitors, settings, width, height, classic, res.is_rtl,
        text_scale,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn draw_overlay_with_rtl(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    monitors: &[MonitorInfo],
    settings: &AppSettings,
    width: f32,
    height: f32,
    classic: bool,
    is_rtl: bool,
    text_scale: f32,
) {
    unsafe {
        let clear = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        rt.Clear(Some(&clear));

        let radius = if classic { 2.0 } else { 8.0 };
        let full = rect(0.0, 0.0, width, height);
        let rr = D2D1_ROUNDED_RECT {
            rect: full,
            radiusX: radius,
            radiusY: radius,
        };
        if let Some(bg) = brushes.get(rt, palette.overlay_bg) {
            rt.FillRoundedRectangle(&rr, &bg);
        }
        if let Some(border) = brushes.get(rt, palette.border_hairline) {
            let inset = D2D1_ROUNDED_RECT {
                rect: rect(0.5, 0.5, width - 0.5, height - 0.5),
                radiusX: radius,
                radiusY: radius,
            };
            rt.DrawRoundedRectangle(&inset, &border, 1.0, None);
        }

        let text_brush = match brushes.get(rt, palette.text_primary) {
            Some(b) => b,
            None => return,
        };
        let sec_brush = match brushes.get(rt, palette.text_secondary) {
            Some(b) => b,
            None => return,
        };
        let track_brush = match brushes.get(rt, palette.track_bg) {
            Some(b) => b,
            None => return,
        };
        let fill_brush = match brushes.get(rt, palette.accent_fill) {
            Some(b) => b,
            None => return,
        };

        let ts = text_scale.clamp(1.0, 2.25);

        if classic {
            let cols = compute_classic_overlay_columns(monitors.len(), width, height, ts, is_rtl);
            for (m, col) in monitors.iter().zip(cols.iter()) {
                let icon = if m.is_internal || m.monitor_type == MonitorType::Wmi {
                    IconKind::Laptop
                } else {
                    IconKind::Monitor
                };
                draw_vector_icon(rt, res, col.icon_center, 6.5, icon, &sec_brush);

                let level = tt_core::effective_level(m, settings);
                rt.FillRectangle(&col.track_rect, &track_brush);
                let fill = col.fill_rect(level);
                if fill.bottom > fill.top {
                    rt.FillRectangle(&fill, &fill_brush);
                }

                draw_text(
                    rt,
                    res,
                    &format!("{}", level),
                    &res.fmt_overlay_val_center,
                    &col.value_rect,
                    &text_brush,
                );
            }
            return;
        }

        let val_w = (30.0 * ts).ceil();
        let row_h = (28.0 * ts).ceil();
        let val_right = width - 14.0;
        let val_left = val_right - val_w;
        let bar_right = val_left - 4.0;

        let mut y = 12.0;
        let track_half = 2.0;
        let track_r = 2.0;
        for m in monitors {
            let cy = y + row_h * 0.5;
            let icon = if m.is_internal || m.monitor_type == MonitorType::Wmi {
                IconKind::Laptop
            } else {
                IconKind::Monitor
            };
            let icon_pt = mirror_point(D2D_POINT_2F { x: 22.0, y: cy }, width, is_rtl);
            draw_vector_icon(rt, res, icon_pt, 6.5, icon, &sec_brush);

            let bar_r = mirror_rect(
                rect(40.0, cy - track_half, bar_right, cy + track_half),
                width,
                is_rtl,
            );
            let level = tt_core::effective_level(m, settings);
            let t = (level as f32 / 100.0).clamp(0.0, 1.0);
            let fill_r = if is_rtl {
                let fx = bar_r.right - (bar_r.right - bar_r.left) * t;
                rect(fx, bar_r.top, bar_r.right, bar_r.bottom)
            } else {
                let fx = bar_r.left + (bar_r.right - bar_r.left) * t;
                rect(bar_r.left, bar_r.top, fx, bar_r.bottom)
            };
            let tr = D2D1_ROUNDED_RECT {
                rect: bar_r,
                radiusX: track_r,
                radiusY: track_r,
            };
            rt.FillRoundedRectangle(&tr, &track_brush);
            let fr = D2D1_ROUNDED_RECT {
                rect: fill_r,
                radiusX: track_r,
                radiusY: track_r,
            };
            rt.FillRoundedRectangle(&fr, &fill_brush);

            let val_rect = mirror_rect(rect(val_left, y, val_right, y + row_h), width, is_rtl);
            draw_text(
                rt,
                res,
                &format!("{}", level),
                &res.fmt_overlay_val,
                &val_rect,
                &text_brush,
            );
            y += row_h;
        }
    }
}

/// Shared subtle vertical scrollbar rendered along the trailing edge of a scrollable viewport.
unsafe fn draw_scrollbar(
    rt: &ID2D1RenderTarget,
    brushes: &mut BrushCache,
    palette: &Palette,
    viewport: D2D_RECT_F,
    scroll_y: f32,
    max_scroll: f32,
    is_rtl: bool,
) {
    unsafe {
        if max_scroll <= 0.0 {
            return;
        }
        let vp_h = (viewport.bottom - viewport.top).max(1.0);
        let total_h = vp_h + max_scroll;
        let thumb_h = (vp_h * (vp_h / total_h)).clamp(28.0, vp_h);
        let thumb_top = viewport.top + (scroll_y / max_scroll).clamp(0.0, 1.0) * (vp_h - thumb_h);
        let sb = if is_rtl {
            rect(
                viewport.left + 2.0,
                thumb_top,
                viewport.left + 6.0,
                thumb_top + thumb_h,
            )
        } else {
            rect(
                viewport.right - 2.0,
                thumb_top,
                viewport.right + 2.0,
                thumb_top + thumb_h,
            )
        };
        if let Some(b) = brushes.get(rt, palette.text_muted) {
            rt.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: sb,
                    radiusX: 2.0,
                    radiusY: 2.0,
                },
                &b,
            );
        }
    }
}

struct StepperSpec<'a> {
    minus_rect: D2D_RECT_F,
    val_rect: D2D_RECT_F,
    plus_rect: D2D_RECT_F,
    value: &'a str,
    val_fmt: &'a IDWriteTextFormat,
    val_brush: &'a ID2D1SolidColorBrush,
    minus_hovered: bool,
    plus_hovered: bool,
}

#[inline]
fn stepper_val_rect(minus: D2D_RECT_F, plus: D2D_RECT_F) -> D2D_RECT_F {
    rect(
        minus.right.min(plus.right),
        minus.top,
        minus.left.max(plus.left),
        plus.bottom,
    )
}

unsafe fn draw_stepper_control_enabled(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    spec: &StepperSpec<'_>,
    enabled: bool,
) {
    unsafe {
        if enabled {
            draw_stepper_control(rt, res, brushes, palette, spec);
            return;
        }
        let disabled_bg = with_alpha(palette.button_bg, 0.45);
        let disabled_border = with_alpha(palette.button_border, 0.45);
        let disabled_fg = with_alpha(palette.text_muted, 0.7);
        for (r, label) in [(spec.minus_rect, "−"), (spec.plus_rect, "+")] {
            let rr = D2D1_ROUNDED_RECT {
                rect: r,
                radiusX: 5.0,
                radiusY: 5.0,
            };
            if let Some(b) = brushes.get(rt, disabled_bg) {
                rt.FillRoundedRectangle(&rr, &b);
            }
            if let Some(border) = brushes.get(rt, disabled_border) {
                rt.DrawRoundedRectangle(&rr, &border, 1.0, None);
            }
            if let Some(fg) = brushes.get(rt, disabled_fg) {
                draw_text(rt, res, label, &res.fmt_button, &r, &fg);
            }
        }
        if let Some(fg) = brushes.get(rt, disabled_fg) {
            draw_text(rt, res, spec.value, spec.val_fmt, &spec.val_rect, &fg);
        } else {
            draw_text(
                rt,
                res,
                spec.value,
                spec.val_fmt,
                &spec.val_rect,
                spec.val_brush,
            );
        }
    }
}

unsafe fn draw_stepper_control(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    spec: &StepperSpec<'_>,
) {
    draw_segment_button(
        rt,
        res,
        brushes,
        palette,
        spec.minus_rect,
        "−",
        false,
        spec.minus_hovered,
    );
    draw_text(
        rt,
        res,
        spec.value,
        spec.val_fmt,
        &spec.val_rect,
        spec.val_brush,
    );
    draw_segment_button(
        rt,
        res,
        brushes,
        palette,
        spec.plus_rect,
        "+",
        false,
        spec.plus_hovered,
    );
}

struct SegmentRowCtx<'a> {
    rt: &'a ID2D1RenderTarget,
    res: &'a RenderResources,
    palette: &'a Palette,
    text_brush: &'a ID2D1SolidColorBrush,
    content_left: f32,
    content_right: f32,
    is_rtl: bool,
    hovered: SettingsHit,
    pressed: SettingsHit,
}

unsafe fn draw_labeled_segment_row<const N: usize>(
    ctx: &SegmentRowCtx<'_>,
    brushes: &mut BrushCache,
    label: &str,
    segments: &[(D2D_RECT_F, &str, bool, SettingsHit); N],
) {
    if N == 0 {
        return;
    }
    let rects = std::array::from_fn::<_, N, _>(|i| segments[i].0);
    let label_rect =
        segment_group_label_rect(ctx.content_left, ctx.content_right, &rects, ctx.is_rtl);
    draw_text(
        ctx.rt,
        ctx.res,
        label,
        &ctx.res.fmt_body,
        &label_rect,
        ctx.text_brush,
    );
    for &(seg_rect, seg_label, active, hit) in segments {
        draw_segment_button_ex(
            ctx.rt,
            ctx.res,
            brushes,
            ctx.palette,
            seg_rect,
            seg_label,
            active,
            ctx.hovered == hit,
            ctx.pressed == hit,
        );
    }
}

unsafe fn draw_progress_bar(
    rt: &ID2D1RenderTarget,
    brushes: &mut BrushCache,
    palette: &Palette,
    bar_rect: D2D_RECT_F,
    fraction: f32,
    radius: f32,
) {
    unsafe {
        if let Some(tr) = brushes.get(rt, palette.track_bg) {
            rt.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: bar_rect,
                    radiusX: radius,
                    radiusY: radius,
                },
                &tr,
            );
        }
        let fill_r = rect(
            bar_rect.left,
            bar_rect.top,
            bar_rect.left + (bar_rect.right - bar_rect.left) * fraction,
            bar_rect.bottom,
        );
        if let Some(fb) = brushes.get(rt, palette.accent_fill) {
            rt.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: fill_r,
                    radiusX: radius,
                    radiusY: radius,
                },
                &fb,
            );
        }
    }
}

/// Computes the label rectangle opposite a trailing control in either LTR or RTL layout.
#[inline]
fn row_label_rect(
    content_left: f32,
    content_right: f32,
    control: D2D_RECT_F,
    is_rtl: bool,
    pad_y: f32,
) -> D2D_RECT_F {
    if is_rtl {
        rect(
            (control.right + 10.0).min(content_right),
            control.top - pad_y,
            content_right,
            control.bottom + pad_y,
        )
    } else {
        rect(
            content_left,
            control.top - pad_y,
            (control.left - 10.0).max(content_left),
            control.bottom + pad_y,
        )
    }
}

/// Computes the label rectangle opposite a multi-button segmented control group in LTR or RTL.
/// Returns a zero-width degenerate rectangle if `btns` is empty instead of panicking.
#[inline]
fn segment_group_label_rect(
    content_left: f32,
    content_right: f32,
    btns: &[D2D_RECT_F],
    is_rtl: bool,
) -> D2D_RECT_F {
    let Some((first, rest)) = btns.split_first() else {
        return rect(content_left, 0.0, content_left, 0.0);
    };
    let mut union = *first;
    for b in rest {
        union.left = union.left.min(b.left);
        union.right = union.right.max(b.right);
    }
    row_label_rect(content_left, content_right, union, is_rtl, 0.0)
}

pub fn draw_settings_window(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    state: &SettingsRenderState<'_>,
    layout: &SettingsLayout,
) {
    unsafe {
        let width = layout.width;
        let height = layout.height;

        let bg_color = if state.backdrop_transparent {
            palette.window_bg_backdrop
        } else {
            palette.window_bg_solid
        };
        let clear = if state.backdrop_transparent {
            D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }
        } else {
            palette.window_bg_solid
        };
        rt.Clear(Some(&clear));
        if let Some(bg) = brushes.get(rt, bg_color) {
            rt.FillRectangle(&rect(0.0, 0.0, width, height), &bg);
        }

        // Sidebar surface (left in LTR, right in RTL)
        let sb_col = if state.backdrop_transparent {
            palette.sidebar_bg_backdrop
        } else {
            palette.sidebar_bg_solid
        };
        if let Some(sb) = brushes.get(rt, sb_col) {
            rt.FillRectangle(&layout.sidebar_rect, &sb);
        }
        if let Some(div) = brushes.get(rt, palette.divider) {
            let div_x = if layout.is_rtl {
                layout.sidebar_rect.left - 0.5
            } else {
                layout.sidebar_rect.right + 0.5
            };
            rt.DrawLine(
                D2D_POINT_2F { x: div_x, y: 0.0 },
                D2D_POINT_2F {
                    x: div_x,
                    y: height,
                },
                &div,
                1.0,
                None,
            );
        }

        let text_brush = match brushes.get(rt, palette.text_primary) {
            Some(b) => b,
            None => return,
        };
        let sec_brush = match brushes.get(rt, palette.text_secondary) {
            Some(b) => b,
            None => return,
        };
        let muted_brush = match brushes.get(rt, palette.text_muted) {
            Some(b) => b,
            None => return,
        };

        // Sidebar brand header
        draw_vector_icon(
            rt,
            res,
            layout.brand_icon_center,
            7.5,
            IconKind::Sun,
            &text_brush,
        );
        draw_text(
            rt,
            res,
            &state.strings.title,
            &res.fmt_body_semibold,
            &layout.brand_text_rect,
            &text_brush,
        );

        // Sidebar nav items (clipped to sidebar_viewport for vertical scrolling at 400 DIP / 225%)
        rt.PushAxisAlignedClip(&layout.sidebar_viewport, D2D1_ANTIALIAS_MODE_ALIASED);
        let nav_icons = [
            IconKind::Sliders,
            IconKind::Monitor,
            IconKind::Contrast,
            IconKind::Clock,
            IconKind::Keyboard,
            IconKind::Sensor,
            IconKind::Info,
        ];
        for (i, tab) in SettingsTab::ALL.iter().enumerate() {
            let r = layout.tab_rects[i];
            if r.bottom < layout.sidebar_viewport.top || r.top > layout.sidebar_viewport.bottom {
                continue;
            }
            let active = *tab == state.active_tab;
            let hovered = state.hovered == SettingsHit::Tab(*tab);
            let pressed = state.pressed == SettingsHit::Tab(*tab);
            if pressed || active || hovered {
                let col = if pressed {
                    palette.button_active_bg
                } else if active {
                    palette.row_hover_bg
                } else {
                    with_alpha(palette.row_hover_bg, palette.row_hover_bg.a * 0.7)
                };
                if let Some(b) = brushes.get(rt, col) {
                    let rr = D2D1_ROUNDED_RECT {
                        rect: r,
                        radiusX: 5.0,
                        radiusY: 5.0,
                    };
                    rt.FillRoundedRectangle(&rr, &b);
                }
            }
            if active && let Some(ab) = brushes.get(rt, palette.accent_fill) {
                let bar_rect = if layout.is_rtl {
                    rect(r.right - 4.0, r.top + 8.0, r.right - 1.0, r.bottom - 8.0)
                } else {
                    rect(r.left + 1.0, r.top + 8.0, r.left + 4.0, r.bottom - 8.0)
                };
                let bar = D2D1_ROUNDED_RECT {
                    rect: bar_rect,
                    radiusX: 1.5,
                    radiusY: 1.5,
                };
                rt.FillRoundedRectangle(&bar, &ab);
            }
            let icon_col = if pressed {
                palette.button_active_fg
            } else if active {
                palette.accent_text
            } else {
                palette.text_secondary
            };
            let icon_x = if layout.is_rtl {
                r.right - 18.0
            } else {
                r.left + 18.0
            };
            let label_r = if layout.is_rtl {
                rect(r.left + 8.0, r.top, r.right - 34.0, r.bottom)
            } else {
                rect(r.left + 34.0, r.top, r.right - 8.0, r.bottom)
            };
            if let Some(ib) = brushes.get(rt, icon_col) {
                draw_vector_icon(
                    rt,
                    res,
                    D2D_POINT_2F {
                        x: icon_x,
                        y: (r.top + r.bottom) * 0.5,
                    },
                    6.5,
                    nav_icons[i],
                    &ib,
                );
            }
            let pressed_brush = if pressed {
                brushes.get(rt, palette.button_active_fg)
            } else {
                None
            };
            let label_brush = if let Some(ref pb) = pressed_brush {
                pb
            } else if active {
                &text_brush
            } else {
                &sec_brush
            };
            draw_text(
                rt,
                res,
                tab.label(state.strings),
                if active {
                    &res.fmt_body_semibold
                } else {
                    &res.fmt_body
                },
                &label_r,
                label_brush,
            );
        }
        rt.PopAxisAlignedClip();
        draw_scrollbar(
            rt,
            brushes,
            palette,
            layout.sidebar_viewport,
            layout.sidebar_scroll_y,
            layout.sidebar_max_scroll,
            layout.is_rtl,
        );

        // Right pane section title
        draw_text(
            rt,
            res,
            state.active_tab.label(state.strings),
            &res.fmt_section_title,
            &layout.section_title_rect,
            &text_brush,
        );
        if let Some(div) = brushes.get(rt, palette.divider) {
            rt.DrawLine(
                D2D_POINT_2F {
                    x: layout.content_left,
                    y: layout.section_divider_y,
                },
                D2D_POINT_2F {
                    x: layout.content_right,
                    y: layout.section_divider_y,
                },
                &div,
                1.0,
                None,
            );
        }

        // Tab content
        let tab_brushes = TabBrushes {
            text: &text_brush,
            sec: &sec_brush,
            muted: &muted_brush,
        };
        match state.active_tab {
            SettingsTab::General => {
                draw_tab_general(rt, res, brushes, palette, state, layout, tab_brushes)
            }
            SettingsTab::Monitors => {
                draw_tab_monitors(rt, res, brushes, palette, state, layout, tab_brushes)
            }
            SettingsTab::Features => {
                draw_tab_features(rt, res, brushes, palette, state, layout, tab_brushes)
            }
            SettingsTab::TimeAdjustments => {
                draw_tab_time(rt, res, brushes, palette, state, layout, tab_brushes)
            }
            SettingsTab::Hotkeys => {
                draw_tab_hotkeys(rt, res, brushes, palette, state, layout, tab_brushes)
            }
            SettingsTab::LightSensor => {
                draw_tab_sensor(rt, res, brushes, palette, state, layout, tab_brushes)
            }
            SettingsTab::About => {
                draw_tab_about(rt, res, brushes, palette, state, layout, tab_brushes)
            }
        }

        // Footer Close button
        draw_segment_button_ex(
            rt,
            res,
            brushes,
            palette,
            layout.close_btn,
            &state.strings.close_label,
            false,
            state.hovered == SettingsHit::CloseButton,
            state.pressed == SettingsHit::CloseButton,
        );

        // Keyboard focus ring for the active settings control
        let canonical_focused = crate::a11y_tree::canonical_settings_focus_hit(state.focused);
        if state.keyboard_focus_visible
            && canonical_focused != SettingsHit::None
            && let Some((_, focus_rect)) = layout
                .focus_order(state.settings)
                .into_iter()
                .find(|(hit, _)| *hit == canonical_focused)
        {
            let clip_rect = if matches!(canonical_focused, SettingsHit::Tab(_)) {
                Some(layout.sidebar_viewport)
            } else if is_scrollable_settings_hit(state.active_tab, canonical_focused) {
                Some(layout.viewport)
            } else {
                None
            };
            if let Some(cr) = clip_rect {
                rt.PushAxisAlignedClip(&cr, D2D1_ANTIALIAS_MODE_ALIASED);
            }
            draw_focus_ring(rt, brushes, palette, focus_rect, 5.0);
            if clip_rect.is_some() {
                rt.PopAxisAlignedClip();
            }
        }
    }
}

unsafe fn draw_tab_general(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    state: &SettingsRenderState<'_>,
    layout: &SettingsLayout,
    tab_brushes: TabBrushes<'_>,
) {
    unsafe {
        let text_brush = tab_brushes.text;
        let muted_brush = tab_brushes.muted;
        let cl = layout.content_left;
        let cr = layout.content_right;
        let is_rtl = layout.is_rtl;
        let s = state.strings;

        rt.PushAxisAlignedClip(&layout.viewport, D2D1_ANTIALIAS_MODE_ALIASED);

        if let (Some(warn_msg), Some(br)) = (state.settings_warning, layout.warning_banner_rect) {
            let fill = with_alpha(palette.status_warn, 0.14);
            let border = palette.status_warn_border;
            let rr = D2D1_ROUNDED_RECT {
                rect: br,
                radiusX: 6.0,
                radiusY: 6.0,
            };
            if let Some(bg_brush) = brushes.get(rt, fill) {
                rt.FillRoundedRectangle(&rr, &bg_brush);
            }
            if let Some(border_brush) = brushes.get(rt, border) {
                rt.DrawRoundedRectangle(&rr, &border_brush, 1.0, None);
            }
            let msg_rect = if let Some(d) = layout.warning_dismiss_btn {
                if is_rtl {
                    rect(
                        d.right + 8.0,
                        br.top + 2.0,
                        br.right - 10.0,
                        br.bottom - 2.0,
                    )
                } else {
                    rect(br.left + 10.0, br.top + 2.0, d.left - 8.0, br.bottom - 2.0)
                }
            } else {
                rect(
                    br.left + 10.0,
                    br.top + 2.0,
                    br.right - 10.0,
                    br.bottom - 2.0,
                )
            };
            draw_text(rt, res, warn_msg, &res.fmt_caption, &msg_rect, text_brush);
            if let Some(dismiss_r) = layout.warning_dismiss_btn {
                draw_segment_button(
                    rt,
                    res,
                    brushes,
                    palette,
                    dismiss_r,
                    &s.dismiss_label,
                    false,
                    state.hovered == SettingsHit::DismissSettingsWarning,
                );
            }
        }

        // Language selector row + expandable native endonym list
        let lang_label_rect = row_label_rect(cl, cr, layout.language_btn, is_rtl, 0.0);
        draw_text(
            rt,
            res,
            &s.language_label,
            &res.fmt_body,
            &lang_label_rect,
            text_brush,
        );
        let current_lang_name = if state.settings.language.eq_ignore_ascii_case("system") {
            s.language_system_label.as_ref()
        } else {
            tt_i18n::LANGUAGES
                .iter()
                .find(|l| l.code.eq_ignore_ascii_case(&state.settings.language))
                .map(|l| l.name)
                .unwrap_or(s.language_system_label.as_ref())
        };
        let lang_chevron = if layout.language_option_rects.is_empty() {
            "▾"
        } else {
            "▴"
        };
        let lang_btn_label = format!("{current_lang_name}  {lang_chevron}");
        draw_segment_button_ex(
            rt,
            res,
            brushes,
            palette,
            layout.language_btn,
            &lang_btn_label,
            !layout.language_option_rects.is_empty(),
            state.hovered == SettingsHit::LanguageSelector,
            state.pressed == SettingsHit::LanguageSelector,
        );
        if !layout.language_option_rects.is_empty() {
            for (i, &opt_r) in layout.language_option_rects.iter().enumerate() {
                if opt_r.bottom < layout.viewport.top - 4.0
                    || opt_r.top > layout.viewport.bottom + 4.0
                {
                    continue;
                }
                let (opt_label, is_selected) = if i == 0 {
                    (
                        s.language_system_label.as_ref(),
                        state.settings.language.eq_ignore_ascii_case("system"),
                    )
                } else if let Some(lang) = tt_i18n::LANGUAGES.get(i - 1) {
                    (
                        lang.name,
                        state.settings.language.eq_ignore_ascii_case(lang.code),
                    )
                } else {
                    continue;
                };
                draw_segment_button_ex(
                    rt,
                    res,
                    brushes,
                    palette,
                    opt_r,
                    opt_label,
                    is_selected,
                    state.hovered == SettingsHit::LanguageOption(i),
                    state.pressed == SettingsHit::LanguageOption(i),
                );
            }
        }

        let seg_ctx = SegmentRowCtx {
            rt,
            res,
            palette,
            text_brush,
            content_left: cl,
            content_right: cr,
            is_rtl,
            hovered: state.hovered,
            pressed: state.pressed,
        };

        draw_labeled_segment_row(
            &seg_ctx,
            brushes,
            &s.theme_label,
            &[
                (
                    layout.theme_btns[0],
                    s.theme_system_label.as_ref(),
                    state.settings.theme == ThemeMode::System,
                    SettingsHit::ThemeSystem,
                ),
                (
                    layout.theme_btns[1],
                    s.theme_dark_label.as_ref(),
                    state.settings.theme == ThemeMode::Dark,
                    SettingsHit::ThemeDark,
                ),
                (
                    layout.theme_btns[2],
                    s.theme_light_label.as_ref(),
                    state.settings.theme == ThemeMode::Light,
                    SettingsHit::ThemeLight,
                ),
            ],
        );

        draw_labeled_segment_row(
            &seg_ctx,
            brushes,
            &s.backdrop_label,
            &[
                (
                    layout.backdrop_btns[0],
                    s.backdrop_mica_label.as_ref(),
                    state.settings.backdrop == BackdropMode::Mica,
                    SettingsHit::BackdropMica,
                ),
                (
                    layout.backdrop_btns[1],
                    s.backdrop_acrylic_label.as_ref(),
                    state.settings.backdrop == BackdropMode::Acrylic,
                    SettingsHit::BackdropAcrylic,
                ),
                (
                    layout.backdrop_btns[2],
                    s.backdrop_solid_label.as_ref(),
                    state.settings.backdrop == BackdropMode::Solid,
                    SettingsHit::BackdropSolid,
                ),
            ],
        );

        draw_labeled_segment_row(
            &seg_ctx,
            brushes,
            &s.overlay_style_label,
            &[
                (
                    layout.overlay_style_btns[0],
                    s.overlay_win11_label.as_ref(),
                    state.settings.overlay_style == OverlayStyle::Win11,
                    SettingsHit::OverlayStyleWin11,
                ),
                (
                    layout.overlay_style_btns[1],
                    s.overlay_classic_label.as_ref(),
                    state.settings.overlay_style == OverlayStyle::Classic,
                    SettingsHit::OverlayStyleClassic,
                ),
            ],
        );

        let is_percent = state
            .settings
            .tray_icon_style
            .eq_ignore_ascii_case("percent");
        draw_labeled_segment_row(
            &seg_ctx,
            brushes,
            &s.tray_style_label,
            &[
                (
                    layout.tray_style_btns[0],
                    s.tray_sun_label.as_ref(),
                    !is_percent,
                    SettingsHit::TrayStyleSun,
                ),
                (
                    layout.tray_style_btns[1],
                    s.tray_percent_label.as_ref(),
                    is_percent,
                    SettingsHit::TrayStylePercent,
                ),
            ],
        );

        let is_ddc_sleep = state.settings.sleep_action.eq_ignore_ascii_case("ddc");
        draw_labeled_segment_row(
            &seg_ctx,
            brushes,
            &s.sleep_action_label,
            &[
                (
                    layout.sleep_action_btns[0],
                    s.sleep_windows_label.as_ref(),
                    !is_ddc_sleep,
                    SettingsHit::SleepActionWindows,
                ),
                (
                    layout.sleep_action_btns[1],
                    s.sleep_ddc_label.as_ref(),
                    is_ddc_sleep,
                    SettingsHit::SleepActionDdc,
                ),
            ],
        );

        draw_text(
            rt,
            res,
            &s.taskbar_pos_label,
            &res.fmt_body,
            &row_label_rect(cl, cr, layout.taskbar_pos_btn, is_rtl, 0.0),
            text_brush,
        );
        let tb_label = match state
            .settings
            .override_taskbar_position
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("bottom") => s.taskbar_bottom_label.as_ref(),
            Some("top") => s.taskbar_top_label.as_ref(),
            Some("left") => s.taskbar_left_label.as_ref(),
            Some("right") => s.taskbar_right_label.as_ref(),
            _ => s.taskbar_auto_label.as_ref(),
        };
        draw_segment_button_ex(
            rt,
            res,
            brushes,
            palette,
            layout.taskbar_pos_btn,
            tb_label,
            state.settings.override_taskbar_position.is_some(),
            state.hovered == SettingsHit::TaskbarPosCycle,
            state.pressed == SettingsHit::TaskbarPosCycle,
        );

        draw_labeled_segment_row(
            &seg_ctx,
            brushes,
            &s.taskbar_scroll_label,
            &[
                (
                    layout.taskbar_scroll_btns[0],
                    s.taskbar_scroll_off_label.as_ref(),
                    state.settings.taskbar_scroll_mode == tt_core::TaskbarScrollMode::Off,
                    SettingsHit::TaskbarScrollOff,
                ),
                (
                    layout.taskbar_scroll_btns[1],
                    s.taskbar_scroll_tray_label.as_ref(),
                    state.settings.taskbar_scroll_mode == tt_core::TaskbarScrollMode::TrayIconOnly,
                    SettingsHit::TaskbarScrollTrayOnly,
                ),
                (
                    layout.taskbar_scroll_btns[2],
                    s.taskbar_scroll_full_label.as_ref(),
                    state.settings.taskbar_scroll_mode == tt_core::TaskbarScrollMode::FullTaskbar,
                    SettingsHit::TaskbarScrollFull,
                ),
            ],
        );

        draw_text(
            rt,
            res,
            &s.tray_middle_click_label,
            &res.fmt_body,
            &row_label_rect(cl, cr, layout.tray_middle_click_btn, is_rtl, 0.0),
            text_brush,
        );
        let mid_label = match state.settings.tray_middle_click_action {
            tt_core::TrayMiddleClickAction::None => s.tray_middle_none_label.as_ref(),
            tt_core::TrayMiddleClickAction::TogglePanel => s.tray_middle_toggle_label.as_ref(),
            tt_core::TrayMiddleClickAction::SleepDisplays => s.tray_middle_sleep_label.as_ref(),
            tt_core::TrayMiddleClickAction::RefreshMonitors => s.tray_middle_refresh_label.as_ref(),
        };
        draw_segment_button_ex(
            rt,
            res,
            brushes,
            palette,
            layout.tray_middle_click_btn,
            mid_label,
            state.settings.tray_middle_click_action != tt_core::TrayMiddleClickAction::None,
            state.hovered == SettingsHit::TrayMiddleClickCycle,
            state.pressed == SettingsHit::TrayMiddleClickCycle,
        );

        let toggles = [
            (
                s.auto_launch_label.as_ref(),
                layout.toggle_auto_launch,
                state.settings.auto_launch,
                SettingsHit::ToggleAutoLaunch,
            ),
            (
                s.linked_brightness_label.as_ref(),
                layout.toggle_linked,
                state.settings.linked_levels,
                SettingsHit::ToggleLinked,
            ),
            (
                s.show_percentage_label.as_ref(),
                layout.toggle_percentage,
                state.settings.show_percentage,
                SettingsHit::TogglePercentage,
            ),
            (
                s.compact_panel_label.as_ref(),
                layout.toggle_compact,
                state.settings.compact_panel,
                SettingsHit::ToggleCompactPanel,
            ),
            (
                s.hide_closed_lid_label.as_ref(),
                layout.toggle_hide_lid,
                state.settings.hide_closed_lid,
                SettingsHit::ToggleHideClosedLid,
            ),
            (
                s.hardware_rendering_label.as_ref(),
                layout.toggle_hardware_rendering,
                state.settings.hardware_rendering,
                SettingsHit::ToggleHardwareRendering,
            ),
            (
                s.use_mock_label.as_ref(),
                layout.toggle_mock,
                state.settings.use_mock_monitors,
                SettingsHit::ToggleMock,
            ),
            (
                s.invert_scroll_label.as_ref(),
                layout.toggle_invert_scroll,
                state.settings.invert_scroll,
                SettingsHit::ToggleInvertScroll,
            ),
            (
                s.disable_overlay_label.as_ref(),
                layout.toggle_disable_overlay,
                state.settings.disable_overlay,
                SettingsHit::ToggleDisableOverlay,
            ),
            (
                s.apply_brightness_startup_label.as_ref(),
                layout.toggle_apply_brightness_startup,
                state.settings.apply_brightness_at_startup,
                SettingsHit::ToggleApplyBrightnessAtStartup,
            ),
            (
                s.auto_apply_brightness_label.as_ref(),
                layout.toggle_auto_apply_brightness,
                state.settings.auto_apply_brightness,
                SettingsHit::ToggleAutoApplyBrightness,
            ),
            (
                s.ac_profile_label.as_ref(),
                layout.toggle_ac_profile,
                state.settings.ac_brightness_profile_enabled,
                SettingsHit::ToggleAcBrightnessProfile,
            ),
            (
                s.battery_profile_label.as_ref(),
                layout.toggle_battery_profile,
                state.settings.battery_brightness_profile_enabled,
                SettingsHit::ToggleBatteryBrightnessProfile,
            ),
        ];
        for (label, tr, on, hit) in toggles {
            draw_text(
                rt,
                res,
                label,
                &res.fmt_body,
                &row_label_rect(cl, cr, tr, is_rtl, 3.0),
                text_brush,
            );
            draw_toggle(rt, brushes, palette, tr, on, state.hovered == hit);
        }

        if let Some(skip_lbl_r) = layout.skip_auto_apply_label_rect {
            draw_text(
                rt,
                res,
                &s.skip_auto_apply_label,
                &res.fmt_caption,
                &skip_lbl_r,
                muted_brush,
            );
            for (i, r) in layout.skip_auto_apply_btns.iter().enumerate() {
                if let Some(m) = state.monitors.get(i) {
                    let name = state
                        .settings
                        .custom_names
                        .get(&m.key)
                        .map(String::as_str)
                        .unwrap_or(&m.name);
                    let skipped = state
                        .settings
                        .skip_auto_apply_displays
                        .iter()
                        .any(|k| k == &m.key || k == &m.id);
                    draw_segment_button_ex(
                        rt,
                        res,
                        brushes,
                        palette,
                        *r,
                        name,
                        skipped,
                        state.hovered == SettingsHit::ToggleSkipAutoApplyMonitor(i),
                        state.pressed == SettingsHit::ToggleSkipAutoApplyMonitor(i),
                    );
                }
            }
        }

        draw_text(
            rt,
            res,
            &s.ac_level_label,
            &res.fmt_body,
            &layout.ac_level_label_rect,
            text_brush,
        );
        let ac_val = format!("{}%", state.settings.ac_brightness_level);
        draw_stepper_control(
            rt,
            res,
            brushes,
            palette,
            &StepperSpec {
                minus_rect: layout.ac_level_minus,
                val_rect: stepper_val_rect(layout.ac_level_minus, layout.ac_level_plus),
                plus_rect: layout.ac_level_plus,
                value: &ac_val,
                val_fmt: &res.fmt_button,
                val_brush: text_brush,
                minus_hovered: state.hovered == SettingsHit::AcBrightnessMinus,
                plus_hovered: state.hovered == SettingsHit::AcBrightnessPlus,
            },
        );

        draw_text(
            rt,
            res,
            &s.battery_level_label,
            &res.fmt_body,
            &layout.battery_level_label_rect,
            text_brush,
        );
        let bat_val = format!("{}%", state.settings.battery_brightness_level);
        draw_stepper_control(
            rt,
            res,
            brushes,
            palette,
            &StepperSpec {
                minus_rect: layout.battery_level_minus,
                val_rect: stepper_val_rect(layout.battery_level_minus, layout.battery_level_plus),
                plus_rect: layout.battery_level_plus,
                value: &bat_val,
                val_fmt: &res.fmt_button,
                val_brush: text_brush,
                minus_hovered: state.hovered == SettingsHit::BatteryBrightnessMinus,
                plus_hovered: state.hovered == SettingsHit::BatteryBrightnessPlus,
            },
        );

        draw_text(
            rt,
            res,
            &s.scroll_step_label,
            &res.fmt_body,
            &layout.scroll_step_label_rect,
            text_brush,
        );
        let scroll_val = format!("{}", state.settings.scroll_amount);
        draw_stepper_control(
            rt,
            res,
            brushes,
            palette,
            &StepperSpec {
                minus_rect: layout.scroll_minus,
                val_rect: stepper_val_rect(layout.scroll_minus, layout.scroll_plus),
                plus_rect: layout.scroll_plus,
                value: &scroll_val,
                val_fmt: &res.fmt_button,
                val_brush: text_brush,
                minus_hovered: state.hovered == SettingsHit::ScrollMinus,
                plus_hovered: state.hovered == SettingsHit::ScrollPlus,
            },
        );

        draw_text(
            rt,
            res,
            &s.overlay_timeout_label,
            &res.fmt_body,
            &layout.overlay_timeout_label_rect,
            text_brush,
        );
        let secs = state.settings.overlay_timeout_ms as f32 / 1000.0;
        let ov_val = format!("{secs:.1}s");
        draw_stepper_control(
            rt,
            res,
            brushes,
            palette,
            &StepperSpec {
                minus_rect: layout.overlay_timeout_minus,
                val_rect: stepper_val_rect(
                    layout.overlay_timeout_minus,
                    layout.overlay_timeout_plus,
                ),
                plus_rect: layout.overlay_timeout_plus,
                value: &ov_val,
                val_fmt: &res.fmt_button,
                val_brush: text_brush,
                minus_hovered: state.hovered == SettingsHit::OverlayTimeoutMinus,
                plus_hovered: state.hovered == SettingsHit::OverlayTimeoutPlus,
            },
        );

        rt.PopAxisAlignedClip();
        draw_scrollbar(
            rt,
            brushes,
            palette,
            layout.viewport,
            layout.scroll_y,
            layout.max_scroll,
            is_rtl,
        );

        // Pinned bottom utility buttons (always visible below viewport)
        draw_segment_button_ex(
            rt,
            res,
            brushes,
            palette,
            layout.open_settings_btn,
            &s.open_settings_label,
            false,
            state.hovered == SettingsHit::OpenSettingsFile,
            state.pressed == SettingsHit::OpenSettingsFile,
        );
        if let (Some(confirm_r), Some(cancel_r)) =
            (layout.reset_confirm_btn, layout.reset_cancel_btn)
        {
            draw_danger_button(
                rt,
                res,
                brushes,
                palette,
                confirm_r,
                &s.confirm_reset_label,
                true,
                state.hovered == SettingsHit::ConfirmResetSettings,
                state.pressed == SettingsHit::ConfirmResetSettings,
            );
            draw_segment_button_ex(
                rt,
                res,
                brushes,
                palette,
                cancel_r,
                &s.cancel_label,
                false,
                state.hovered == SettingsHit::CancelResetSettings,
                state.pressed == SettingsHit::CancelResetSettings,
            );
        } else {
            draw_danger_button(
                rt,
                res,
                brushes,
                palette,
                layout.reset_settings_btn,
                &s.reset_settings_label,
                false,
                state.hovered == SettingsHit::ResetSettings,
                state.pressed == SettingsHit::ResetSettings,
            );
        }
        if let Some(report_r) = layout.generate_report_btn {
            draw_segment_button_ex(
                rt,
                res,
                brushes,
                palette,
                report_r,
                &s.generate_report_label,
                false,
                state.hovered == SettingsHit::GenerateReport,
                state.pressed == SettingsHit::GenerateReport,
            );
        }
        if let Some(status) = state.report_status {
            draw_text(
                rt,
                res,
                status,
                &res.fmt_caption,
                &rect(
                    layout.content_left,
                    layout.open_settings_btn.top - 18.0,
                    layout.content_right,
                    layout.open_settings_btn.top - 2.0,
                ),
                muted_brush,
            );
        }
    }
}

#[derive(Clone, Copy)]
struct TabBrushes<'a> {
    text: &'a ID2D1SolidColorBrush,
    sec: &'a ID2D1SolidColorBrush,
    muted: &'a ID2D1SolidColorBrush,
}

unsafe fn draw_tab_monitors(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    state: &SettingsRenderState<'_>,
    layout: &SettingsLayout,
    tab_brushes: TabBrushes<'_>,
) {
    unsafe {
        let TabBrushes {
            text: text_brush,
            sec: sec_brush,
            muted: muted_brush,
        } = tab_brushes;
        let s = state.strings;
        rt.PushAxisAlignedClip(&layout.viewport, D2D1_ANTIALIAS_MODE_ALIASED);

        if let (Some(reason), Some(card)) =
            (layout.monitors_empty_reason, layout.monitors_empty_card)
        {
            draw_card_bg(rt, brushes, palette, card);
            let headline = match reason {
                EmptyDisplayReason::NoDisplays => s.no_monitors.as_ref(),
                EmptyDisplayReason::NoCompatibleDisplays => s.no_compatible_displays.as_ref(),
                EmptyDisplayReason::AllDisplaysHidden => s.empty_all_hidden.as_ref(),
            };
            let row_scale = 1.0 + (layout.text_scale - 1.0) * 0.45;
            draw_text(
                rt,
                res,
                headline,
                &res.fmt_body_semibold,
                &rect(
                    card.left + 14.0,
                    card.top + 10.0,
                    card.right - 14.0,
                    card.top + (52.0 * row_scale).round(),
                ),
                text_brush,
            );
            if reason == EmptyDisplayReason::NoCompatibleDisplays {
                draw_text(
                    rt,
                    res,
                    &s.empty_ddc_osd_hint,
                    &res.fmt_caption,
                    &rect(
                        card.left + 14.0,
                        card.top + (52.0 * row_scale).round(),
                        card.right - 14.0,
                        card.top + (94.0 * row_scale).round(),
                    ),
                    sec_brush,
                );
            }
            if let Some(retry_r) = layout.monitors_retry_rect {
                draw_segment_button_ex(
                    rt,
                    res,
                    brushes,
                    palette,
                    retry_r,
                    &s.retry,
                    false,
                    state.hovered == SettingsHit::MonitorsRetry,
                    state.pressed == SettingsHit::MonitorsRetry,
                );
            }
            if let Some(link_r) = layout.monitors_troubleshoot_rect {
                draw_link_button(
                    rt,
                    res,
                    brushes,
                    palette,
                    link_r,
                    &s.troubleshooting_link_label,
                    state.hovered == SettingsHit::MonitorsTroubleshootingLink,
                    false,
                );
            }
        }

        let is_rtl = layout.is_rtl;
        let cl = layout.content_left;
        let cr = layout.content_right;
        if layout.toggle_sort_by_layout.bottom >= layout.viewport.top
            && layout.toggle_sort_by_layout.top <= layout.viewport.bottom
        {
            draw_text(
                rt,
                res,
                &s.sort_by_layout_label,
                &res.fmt_body,
                &row_label_rect(cl, cr, layout.toggle_sort_by_layout, is_rtl, 3.0),
                text_brush,
            );
            draw_toggle(
                rt,
                brushes,
                palette,
                layout.toggle_sort_by_layout,
                state.settings.sort_by_windows_layout,
                state.hovered == SettingsHit::ToggleSortByWindowsLayout,
            );
        }

        if state.monitors.is_empty() {
            rt.PopAxisAlignedClip();
            return;
        }

        for (i, card_l) in layout.monitor_cards.iter().enumerate() {
            let Some(m) = state.monitors.get(i) else {
                break;
            };
            if card_l.card.bottom < layout.viewport.top || card_l.card.top > layout.viewport.bottom
            {
                continue;
            }
            draw_card_bg(rt, brushes, palette, card_l.card);
            if state.dragging_monitor == Some(i)
                && let Some(stroke) = brushes.get(rt, palette.accent_fill)
            {
                rt.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: card_l.card,
                        radiusX: 8.0,
                        radiusY: 8.0,
                    },
                    &stroke,
                    1.5,
                    None,
                );
            }

            // 6-dot drag grip handle
            let grip_color = if state.dragging_monitor == Some(i)
                || state.hovered == SettingsHit::MonitorDragHandle(i)
            {
                palette.accent_fill
            } else {
                palette.text_secondary
            };
            if let Some(gb) = brushes.get(rt, grip_color) {
                let cx = (card_l.drag_handle.left + card_l.drag_handle.right) * 0.5;
                let cy = (card_l.drag_handle.top + card_l.drag_handle.bottom) * 0.5;
                for row in [-4.5_f32, 0.0, 4.5] {
                    for col in [-2.5_f32, 2.5] {
                        let dot = rect(
                            cx + col - 1.2,
                            cy + row - 1.2,
                            cx + col + 1.2,
                            cy + row + 1.2,
                        );
                        rt.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: dot,
                                radiusX: 1.2,
                                radiusY: 1.2,
                            },
                            &gb,
                        );
                    }
                }
            }

            let name = monitor_display_name(m, state.settings);
            let badge = monitor_badge_text(m, state.settings);
            draw_text(
                rt,
                res,
                name,
                &res.fmt_body_semibold,
                &card_l.name_rect,
                text_brush,
            );
            draw_segment_button_ex(
                rt,
                res,
                brushes,
                palette,
                card_l.rename_btn,
                &s.rename_label,
                false,
                state.hovered == SettingsHit::MonitorRename(i),
                state.pressed == SettingsHit::MonitorRename(i),
            );
            draw_segment_button_ex(
                rt,
                res,
                brushes,
                palette,
                card_l.move_up,
                "↑",
                false,
                state.hovered == SettingsHit::MonitorMoveUp(i),
                state.pressed == SettingsHit::MonitorMoveUp(i),
            );
            draw_segment_button_ex(
                rt,
                res,
                brushes,
                palette,
                card_l.move_down,
                "↓",
                false,
                state.hovered == SettingsHit::MonitorMoveDown(i),
                state.pressed == SettingsHit::MonitorMoveDown(i),
            );
            if let Some(bg) = brushes.get(rt, palette.badge_bg) {
                rt.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: card_l.badge_rect,
                        radiusX: 4.0,
                        radiusY: 4.0,
                    },
                    &bg,
                );
            }
            draw_text(
                rt,
                res,
                &format!("{badge} · {}", m.connector),
                &res.fmt_badge,
                &card_l.badge_rect,
                sec_brush,
            );

            let (min_r, max_r) = resolve_remap(state.settings, m);
            let info = format!(
                "{}: {}%   ·   {}: {}%   ·   {}: {}/{}",
                s.brightness_label,
                m.brightness,
                s.contrast_label,
                m.contrast,
                s.raw_label,
                m.brightness_raw,
                m.effective_max()
            );
            draw_text(
                rt,
                res,
                &info,
                &res.fmt_caption,
                &card_l.info_rect,
                muted_brush,
            );

            // Interactive Min / Max brightness steppers
            draw_text(
                rt,
                res,
                &s.min_label,
                &res.fmt_caption,
                &card_l.min_label_rect,
                sec_brush,
            );
            let min_val = format!("{min_r}%");
            draw_stepper_control(
                rt,
                res,
                brushes,
                palette,
                &StepperSpec {
                    minus_rect: card_l.min_minus,
                    val_rect: card_l.min_val,
                    plus_rect: card_l.min_plus,
                    value: &min_val,
                    val_fmt: &res.fmt_button,
                    val_brush: text_brush,
                    minus_hovered: state.hovered == SettingsHit::MonitorMinMinus(i),
                    plus_hovered: state.hovered == SettingsHit::MonitorMinPlus(i),
                },
            );

            draw_text(
                rt,
                res,
                &s.max_label,
                &res.fmt_caption,
                &card_l.max_label_rect,
                sec_brush,
            );
            let max_val = format!("{max_r}%");
            draw_stepper_control(
                rt,
                res,
                brushes,
                palette,
                &StepperSpec {
                    minus_rect: card_l.max_minus,
                    val_rect: card_l.max_val,
                    plus_rect: card_l.max_plus,
                    value: &max_val,
                    val_fmt: &res.fmt_button,
                    val_brush: text_brush,
                    minus_hovered: state.hovered == SettingsHit::MonitorMaxMinus(i),
                    plus_hovered: state.hovered == SettingsHit::MonitorMaxPlus(i),
                },
            );

            let vcp_override = state
                .settings
                .user_vcp_overrides
                .get(&m.id)
                .or_else(|| state.settings.user_vcp_overrides.get(&m.key))
                .copied();
            let vcp_label = match vcp_override {
                Some(code) => format!("VCP: 0x{code:02X}"),
                None => s.vcp_auto_label.to_string(),
            };
            draw_segment_button_ex(
                rt,
                res,
                brushes,
                palette,
                card_l.vcp_btn,
                &vcp_label,
                vcp_override.is_some(),
                state.hovered == SettingsHit::MonitorCycleVcp(i),
                state.pressed == SettingsHit::MonitorCycleVcp(i),
            );

            let hidden = state
                .settings
                .hidden_displays
                .iter()
                .any(|k| k == &m.key || k == &m.id);
            let ddc_off = state
                .settings
                .disabled_ddc_displays
                .iter()
                .any(|k| k == &m.key || k == &m.id);
            let hdr_sdr = state
                .settings
                .sdr_as_main_slider
                .iter()
                .any(|k| k == &m.key || k == &m.id);
            let gamma = state
                .settings
                .gamma_as_main_slider
                .iter()
                .any(|k| k == &m.key || k == &m.id);
            let extend_min = state
                .settings
                .extend_minimum_displays
                .iter()
                .any(|k| k == &m.key || k == &m.id);

            draw_segment_button_ex(
                rt,
                res,
                brushes,
                palette,
                card_l.toggle_hide,
                if hidden {
                    &s.hidden_label
                } else {
                    &s.hide_label
                },
                hidden,
                state.hovered == SettingsHit::MonitorToggleHide(i),
                state.pressed == SettingsHit::MonitorToggleHide(i),
            );
            draw_segment_button_ex(
                rt,
                res,
                brushes,
                palette,
                card_l.toggle_disable_ddc,
                if ddc_off {
                    &s.ddc_off_label
                } else {
                    &s.ddc_on_label
                },
                ddc_off,
                state.hovered == SettingsHit::MonitorToggleDisableDdc(i),
                state.pressed == SettingsHit::MonitorToggleDisableDdc(i),
            );
            draw_segment_button_ex(
                rt,
                res,
                brushes,
                palette,
                card_l.toggle_hdr_sdr,
                &s.hdr_sdr_label,
                hdr_sdr,
                state.hovered == SettingsHit::MonitorToggleHdrSdr(i),
                state.pressed == SettingsHit::MonitorToggleHdrSdr(i),
            );
            draw_segment_button_ex(
                rt,
                res,
                brushes,
                palette,
                card_l.toggle_gamma,
                &s.gamma_label,
                gamma,
                state.hovered == SettingsHit::MonitorToggleGamma(i),
                state.pressed == SettingsHit::MonitorToggleGamma(i),
            );
            draw_segment_button_ex(
                rt,
                res,
                brushes,
                palette,
                card_l.toggle_extend_min,
                &s.extend_min_label,
                extend_min,
                state.hovered == SettingsHit::MonitorToggleExtendMin(i),
                state.pressed == SettingsHit::MonitorToggleExtendMin(i),
            );
            let bp_pct = tt_core::resolve_extended_minimum_breakpoint(state.settings, m)
                .unwrap_or(tt_core::EXTENDED_MINIMUM_BREAKPOINT_DEFAULT);
            let bp_val = format!("{bp_pct}%");
            draw_text(
                rt,
                res,
                &s.extend_min_bp_label,
                &res.fmt_caption,
                &card_l.ext_min_bp_label_rect,
                muted_brush,
            );
            draw_stepper_control(
                rt,
                res,
                brushes,
                palette,
                &StepperSpec {
                    minus_rect: card_l.ext_min_bp_minus,
                    val_rect: card_l.ext_min_bp_val,
                    plus_rect: card_l.ext_min_bp_plus,
                    value: &bp_val,
                    val_fmt: &res.fmt_button,
                    val_brush: text_brush,
                    minus_hovered: state.hovered == SettingsHit::MonitorExtMinBpMinus(i),
                    plus_hovered: state.hovered == SettingsHit::MonitorExtMinBpPlus(i),
                },
            );
            let cal_pts = state.settings.calibration_points.get(&m.key);
            let cal_count = cal_pts.map(|v| v.len()).unwrap_or(0);
            let cal_summary = if cal_count == 0 {
                format!("{}: 0", s.calibration_label)
            } else {
                format!("{}: {cal_count}", s.calibration_label)
            };
            draw_text(
                rt,
                res,
                &cal_summary,
                &res.fmt_caption,
                &card_l.cal_label_rect,
                muted_brush,
            );
            draw_segment_button_ex(
                rt,
                res,
                brushes,
                palette,
                card_l.cal_add_btn,
                &s.cal_add_label,
                false,
                state.hovered == SettingsHit::MonitorCalAdd(i),
                state.pressed == SettingsHit::MonitorCalAdd(i),
            );
            let (cal_in_str, cal_out_str) = cal_pts
                .and_then(|v| v.last())
                .map(|p| (format!("{:.0}", p.0), format!("{:.0}", p.1)))
                .unwrap_or_else(|| ("--".to_string(), "--".to_string()));
            draw_text(
                rt,
                res,
                &s.cal_in_label,
                &res.fmt_caption,
                &card_l.cal_in_label_rect,
                muted_brush,
            );
            draw_stepper_control(
                rt,
                res,
                brushes,
                palette,
                &StepperSpec {
                    minus_rect: card_l.cal_in_minus,
                    val_rect: card_l.cal_in_val,
                    plus_rect: card_l.cal_in_plus,
                    value: &cal_in_str,
                    val_fmt: &res.fmt_button,
                    val_brush: text_brush,
                    minus_hovered: state.hovered == SettingsHit::MonitorCalInputMinus(i),
                    plus_hovered: state.hovered == SettingsHit::MonitorCalInputPlus(i),
                },
            );
            draw_text(
                rt,
                res,
                &s.cal_out_label,
                &res.fmt_caption,
                &card_l.cal_out_label_rect,
                muted_brush,
            );
            draw_stepper_control(
                rt,
                res,
                brushes,
                palette,
                &StepperSpec {
                    minus_rect: card_l.cal_out_minus,
                    val_rect: card_l.cal_out_val,
                    plus_rect: card_l.cal_out_plus,
                    value: &cal_out_str,
                    val_fmt: &res.fmt_button,
                    val_brush: text_brush,
                    minus_hovered: state.hovered == SettingsHit::MonitorCalOutputMinus(i),
                    plus_hovered: state.hovered == SettingsHit::MonitorCalOutputPlus(i),
                },
            );
            draw_segment_button_ex(
                rt,
                res,
                brushes,
                palette,
                card_l.cal_remove_btn,
                "−",
                false,
                state.hovered == SettingsHit::MonitorCalRemove(i),
                state.pressed == SettingsHit::MonitorCalRemove(i),
            );
            draw_segment_button_ex(
                rt,
                res,
                brushes,
                palette,
                card_l.cal_reset_btn,
                &s.cal_reset_label,
                false,
                state.hovered == SettingsHit::MonitorCalReset(i),
                state.pressed == SettingsHit::MonitorCalReset(i),
            );
            if m.ddc_quarantined {
                if let Some(q_badge) = card_l.quarantine_badge_rect {
                    let fill = D2D1_COLOR_F {
                        r: palette.status_warn.r,
                        g: palette.status_warn.g,
                        b: palette.status_warn.b,
                        a: 0.14,
                    };
                    let rr = D2D1_ROUNDED_RECT {
                        rect: q_badge,
                        radiusX: 4.0,
                        radiusY: 4.0,
                    };
                    if let Some(bg_brush) = brushes.get(rt, fill) {
                        rt.FillRoundedRectangle(&rr, &bg_brush);
                    }
                    if let Some(border_brush) = brushes.get(rt, palette.status_warn_border) {
                        rt.DrawRoundedRectangle(&rr, &border_brush, 1.0, None);
                    }
                    let txt_r = rect(
                        q_badge.left + 8.0,
                        q_badge.top,
                        (q_badge.right - 8.0).max(q_badge.left + 8.0),
                        q_badge.bottom,
                    );
                    draw_text(
                        rt,
                        res,
                        "Paused after driver crash",
                        &res.fmt_caption,
                        &txt_r,
                        text_brush,
                    );
                }
                if let Some(q_btn) = card_l.clear_quarantine_btn {
                    draw_segment_button_ex(
                        rt,
                        res,
                        brushes,
                        palette,
                        q_btn,
                        &s.reenable_ddc_label,
                        true,
                        state.hovered == SettingsHit::MonitorClearQuarantine(i),
                        state.pressed == SettingsHit::MonitorClearQuarantine(i),
                    );
                }
            }
        }

        if state.dragging_monitor.is_some()
            && let Some(slot) = state.drag_insert_index
        {
            let indicator_y = if layout.monitor_cards.is_empty() {
                None
            } else if slot == 0 {
                Some(layout.monitor_cards[0].card.top - 5.0)
            } else if slot >= layout.monitor_cards.len() {
                Some(
                    layout.monitor_cards[layout.monitor_cards.len() - 1]
                        .card
                        .bottom
                        + 5.0,
                )
            } else {
                let prev_bot = layout.monitor_cards[slot - 1].card.bottom;
                let next_top = layout.monitor_cards[slot].card.top;
                Some((prev_bot + next_top) * 0.5)
            };
            if let Some(iy) = indicator_y
                && iy >= layout.viewport.top
                && iy <= layout.viewport.bottom
                && let Some(accent) = brushes.get(rt, palette.accent_fill)
            {
                let line_rect = rect(
                    layout.content_left,
                    iy - 1.5,
                    layout.content_right,
                    iy + 1.5,
                );
                rt.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: line_rect,
                        radiusX: 1.5,
                        radiusY: 1.5,
                    },
                    &accent,
                );
            }
        }

        rt.PopAxisAlignedClip();

        draw_scrollbar(
            rt,
            brushes,
            palette,
            layout.viewport,
            layout.scroll_y,
            layout.max_scroll,
            layout.is_rtl,
        );
    }
}

unsafe fn draw_tab_features(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    state: &SettingsRenderState<'_>,
    layout: &SettingsLayout,
    tab_brushes: TabBrushes<'_>,
) {
    unsafe {
        let text_brush = tab_brushes.text;
        let muted_brush = tab_brushes.muted;
        let s = state.strings;
        let is_rtl = layout.is_rtl;
        rt.PushAxisAlignedClip(&layout.viewport, D2D1_ANTIALIAS_MODE_ALIASED);
        let items = [
            (
                s.feat_contrast_title.as_ref(),
                s.feat_contrast_desc.as_ref(),
                layout.toggle_feat_contrast,
                state.settings.enable_contrast,
                SettingsHit::ToggleFeatureContrast,
            ),
            (
                s.feat_volume_title.as_ref(),
                s.feat_volume_desc.as_ref(),
                layout.toggle_feat_volume,
                state.settings.enable_volume,
                SettingsHit::ToggleFeatureVolume,
            ),
            (
                s.feat_input_title.as_ref(),
                s.feat_input_desc.as_ref(),
                layout.toggle_feat_input,
                state.settings.enable_input_switch,
                SettingsHit::ToggleFeatureInput,
            ),
            (
                s.feat_power_title.as_ref(),
                s.feat_power_desc.as_ref(),
                layout.toggle_feat_power,
                state.settings.enable_power,
                SettingsHit::ToggleFeaturePower,
            ),
            (
                s.feat_check_current_title.as_ref(),
                s.feat_check_current_desc.as_ref(),
                layout.toggle_feat_check_current,
                state.settings.check_current_values,
                SettingsHit::ToggleCheckCurrentValues,
            ),
        ];
        let ts = layout.text_scale.clamp(1.0, 2.25);
        let title_h = if ts <= 1.001 {
            22.0
        } else {
            (22.0 * ts).ceil()
        };
        for (title, sub, tr, on, hit) in items {
            let card_top = if ts <= 1.001 {
                tr.top - 10.0
            } else {
                (tr.top + tr.bottom - layout.features_card_h) * 0.5
            };
            let card = rect(
                layout.content_left,
                card_top,
                layout.content_right,
                card_top + layout.features_card_h,
            );
            draw_card_bg(rt, brushes, palette, card);
            let (text_left, text_right) = if is_rtl {
                (tr.right + 12.0, card.right - 14.0)
            } else {
                (card.left + 14.0, tr.left - 12.0)
            };
            let title_bot = card.top + 4.0 + title_h;
            let desc_top = if ts <= 1.001 {
                card.top + 22.0
            } else {
                title_bot + 2.0
            };
            draw_text(
                rt,
                res,
                title,
                &res.fmt_body_semibold,
                &rect(text_left, card.top + 4.0, text_right, title_bot),
                text_brush,
            );
            draw_text(
                rt,
                res,
                sub,
                &res.fmt_caption,
                &rect(text_left, desc_top, text_right, card.bottom - 4.0),
                muted_brush,
            );
            draw_toggle(rt, brushes, palette, tr, on, state.hovered == hit);
        }
        rt.PopAxisAlignedClip();
        draw_scrollbar(
            rt,
            brushes,
            palette,
            layout.viewport,
            layout.scroll_y,
            layout.max_scroll,
            is_rtl,
        );
    }
}

unsafe fn draw_tab_time(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    state: &SettingsRenderState<'_>,
    layout: &SettingsLayout,
    tab_brushes: TabBrushes<'_>,
) {
    unsafe {
        let TabBrushes {
            text: text_brush,
            sec: sec_brush,
            muted: muted_brush,
        } = tab_brushes;
        let s = state.strings;
        rt.PushAxisAlignedClip(&layout.viewport, D2D1_ANTIALIAS_MODE_ALIASED);
        if state.settings.adjustment_times.is_empty() {
            draw_text(
                rt,
                res,
                &s.no_rules_hint,
                &res.fmt_body,
                &rect(
                    layout.content_left,
                    80.0 - layout.scroll_y,
                    layout.content_right,
                    118.0 - layout.scroll_y,
                ),
                muted_brush,
            );
        } else {
            for (i, row_l) in layout.time_rows.iter().enumerate() {
                let Some(rule) = state.settings.adjustment_times.get(i) else {
                    break;
                };
                if row_l.row.bottom < layout.viewport.top || row_l.row.top > layout.viewport.bottom
                {
                    continue;
                }
                draw_card_bg(rt, brushes, palette, row_l.row);
                let time_or_offset_val: Cow<'_, str> = if rule.sun_event.is_some() {
                    if rule.offset_minutes == 0 {
                        Cow::Borrowed("0m")
                    } else {
                        Cow::Owned(format!("{:+}m", rule.offset_minutes))
                    }
                } else {
                    Cow::Borrowed(rule.time.as_str())
                };
                let time_val_brush = if state.hovered == SettingsHit::TimeRuleEditTime(i)
                    && rule.sun_event.is_none()
                {
                    brushes
                        .get(rt, palette.accent_text)
                        .unwrap_or_else(|| text_brush.clone())
                } else {
                    text_brush.clone()
                };
                draw_stepper_control(
                    rt,
                    res,
                    brushes,
                    palette,
                    &StepperSpec {
                        minus_rect: row_l.time_minus,
                        val_rect: row_l.time_val,
                        plus_rect: row_l.time_plus,
                        value: &time_or_offset_val,
                        val_fmt: &res.fmt_button,
                        val_brush: &time_val_brush,
                        minus_hovered: state.hovered == SettingsHit::TimeRuleTimeMinus(i),
                        plus_hovered: state.hovered == SettingsHit::TimeRuleTimePlus(i),
                    },
                );

                let bright_val = format!("{}%", rule.brightness);
                draw_stepper_control(
                    rt,
                    res,
                    brushes,
                    palette,
                    &StepperSpec {
                        minus_rect: row_l.bright_minus,
                        val_rect: row_l.bright_val,
                        plus_rect: row_l.bright_plus,
                        value: &bright_val,
                        val_fmt: &res.fmt_button,
                        val_brush: sec_brush,
                        minus_hovered: state.hovered == SettingsHit::TimeRuleBrightMinus(i),
                        plus_hovered: state.hovered == SettingsHit::TimeRuleBrightPlus(i),
                    },
                );

                let sun_lbl = match rule.sun_event.as_deref().filter(|v| !v.is_empty()) {
                    Some("sunrise") => s.sun_sunrise_label.as_ref(),
                    Some("sunset") => s.sun_sunset_label.as_ref(),
                    Some("goldenHour") => s.sun_golden_hour_label.as_ref(),
                    Some("dusk") => s.sun_dusk_label.as_ref(),
                    Some(other) => other,
                    None => s.sun_fixed_label.as_ref(),
                };
                draw_segment_button_ex(
                    rt,
                    res,
                    brushes,
                    palette,
                    row_l.sun_btn,
                    sun_lbl,
                    rule.sun_event.is_some(),
                    state.hovered == SettingsHit::TimeRuleCycleSun(i),
                    state.pressed == SettingsHit::TimeRuleCycleSun(i),
                );

                draw_segment_button_ex(
                    rt,
                    res,
                    brushes,
                    palette,
                    row_l.monitors_btn,
                    &s.time_monitors_label,
                    !row_l.monitor_rows.is_empty() || !rule.individual_monitors.is_empty(),
                    state.hovered == SettingsHit::TimeRuleMonitorsToggle(i),
                    state.pressed == SettingsHit::TimeRuleMonitorsToggle(i),
                );

                draw_toggle(
                    rt,
                    brushes,
                    palette,
                    row_l.toggle,
                    rule.enabled,
                    state.hovered == SettingsHit::TimeRuleToggle(i),
                );
                draw_segment_button_ex(
                    rt,
                    res,
                    brushes,
                    palette,
                    row_l.remove_btn,
                    "×",
                    false,
                    state.hovered == SettingsHit::TimeRuleRemove(i),
                    state.pressed == SettingsHit::TimeRuleRemove(i),
                );

                for (mi, mrow) in row_l.monitor_rows.iter().enumerate() {
                    let Some(mon) = state.monitors.get(mi) else {
                        break;
                    };
                    let mon_name = monitor_display_name(mon, state.settings);
                    draw_text(
                        rt,
                        res,
                        mon_name,
                        &res.fmt_caption,
                        &mrow.name_rect,
                        sec_brush,
                    );
                    let overridden = rule
                        .individual_monitors
                        .get(&mon.key)
                        .or_else(|| rule.individual_monitors.get(&mon.id))
                        .copied();
                    let level = overridden.unwrap_or(rule.brightness);
                    let level_txt = format!("{level}%");
                    draw_stepper_control(
                        rt,
                        res,
                        brushes,
                        palette,
                        &StepperSpec {
                            minus_rect: mrow.minus,
                            val_rect: mrow.val,
                            plus_rect: mrow.plus,
                            value: &level_txt,
                            val_fmt: &res.fmt_badge,
                            val_brush: if overridden.is_some() {
                                text_brush
                            } else {
                                muted_brush
                            },
                            minus_hovered: state.hovered
                                == SettingsHit::TimeRuleMonitorMinus(i, mi),
                            plus_hovered: state.hovered == SettingsHit::TimeRuleMonitorPlus(i, mi),
                        },
                    );
                    if let Some(reset_r) = mrow.reset {
                        draw_segment_button_ex(
                            rt,
                            res,
                            brushes,
                            palette,
                            reset_r,
                            "↺",
                            false,
                            state.hovered == SettingsHit::TimeRuleMonitorReset(i, mi),
                            state.pressed == SettingsHit::TimeRuleMonitorReset(i, mi),
                        );
                    }
                }
            }
        }
        draw_segment_button_ex(
            rt,
            res,
            brushes,
            palette,
            layout.time_add_btn,
            &s.add_rule_label,
            false,
            state.hovered == SettingsHit::TimeRuleAdd,
            state.pressed == SettingsHit::TimeRuleAdd,
        );
        draw_text(
            rt,
            res,
            &s.lat_label,
            &res.fmt_caption,
            &layout.lat_label_rect,
            sec_brush,
        );
        let coords_val_brush = if state.hovered == SettingsHit::SunCalcEditCoords {
            brushes
                .get(rt, palette.accent_text)
                .unwrap_or_else(|| text_brush.clone())
        } else {
            text_brush.clone()
        };
        let lat_val = format!("{:.2}°", state.settings.suncalc_lat);
        draw_stepper_control(
            rt,
            res,
            brushes,
            palette,
            &StepperSpec {
                minus_rect: layout.lat_minus,
                val_rect: layout.lat_val,
                plus_rect: layout.lat_plus,
                value: &lat_val,
                val_fmt: &res.fmt_badge,
                val_brush: &coords_val_brush,
                minus_hovered: state.hovered == SettingsHit::SunCalcLatMinus,
                plus_hovered: state.hovered == SettingsHit::SunCalcLatPlus,
            },
        );

        draw_text(
            rt,
            res,
            &s.lon_label,
            &res.fmt_caption,
            &layout.lon_label_rect,
            sec_brush,
        );
        let lon_val = format!("{:.2}°", state.settings.suncalc_lon);
        draw_stepper_control(
            rt,
            res,
            brushes,
            palette,
            &StepperSpec {
                minus_rect: layout.lon_minus,
                val_rect: layout.lon_val,
                plus_rect: layout.lon_plus,
                value: &lon_val,
                val_fmt: &res.fmt_badge,
                val_brush: &coords_val_brush,
                minus_hovered: state.hovered == SettingsHit::SunCalcLonMinus,
                plus_hovered: state.hovered == SettingsHit::SunCalcLonPlus,
            },
        );

        // Scheduling options card (transition speed, animated transitions, startup check, wake catch-up, wake window, sensor priority)
        let card = layout.time_options_card;
        draw_card_bg(rt, brushes, palette, card);
        let speed_lbl = match state.settings.adjustment_time_speed {
            ScheduleTransitionSpeed::Instant => s.speed_instant_label.as_ref(),
            ScheduleTransitionSpeed::Slow => s.speed_slow_label.as_ref(),
            ScheduleTransitionSpeed::Medium => s.speed_medium_label.as_ref(),
            ScheduleTransitionSpeed::Fast => s.speed_fast_label.as_ref(),
            ScheduleTransitionSpeed::VeryFast => s.speed_very_fast_label.as_ref(),
        };
        draw_text(
            rt,
            res,
            &s.time_transition_label,
            &res.fmt_caption,
            &layout.time_speed_label_rect,
            sec_brush,
        );
        draw_segment_button_ex(
            rt,
            res,
            brushes,
            palette,
            layout.time_speed_btn,
            speed_lbl,
            state.settings.adjustment_time_speed != ScheduleTransitionSpeed::Instant,
            state.hovered == SettingsHit::TimeSpeedCycle,
            state.pressed == SettingsHit::TimeSpeedCycle,
        );

        draw_text(
            rt,
            res,
            &s.time_animate_label,
            &res.fmt_caption,
            &layout.time_animate_label_rect,
            sec_brush,
        );
        draw_text(
            rt,
            res,
            &s.time_animate_hint,
            &res.fmt_caption,
            &layout.time_animate_hint_rect,
            muted_brush,
        );
        draw_toggle(
            rt,
            brushes,
            palette,
            layout.time_animate_toggle,
            state.settings.adjustment_time_animate,
            state.hovered == SettingsHit::TimeToggleAnimate,
        );

        draw_text(
            rt,
            res,
            &s.time_startup_check_label,
            &res.fmt_caption,
            &layout.time_startup_label_rect,
            sec_brush,
        );
        draw_toggle(
            rt,
            brushes,
            palette,
            layout.time_startup_toggle,
            state.settings.check_time_at_startup,
            state.hovered == SettingsHit::TimeToggleStartupCheck,
        );

        draw_text(
            rt,
            res,
            &s.time_wake_catchup_label,
            &res.fmt_caption,
            &layout.time_wake_label_rect,
            sec_brush,
        );
        draw_toggle(
            rt,
            brushes,
            palette,
            layout.time_wake_toggle,
            state.settings.check_time_at_startup_after_sleep,
            state.hovered == SettingsHit::TimeToggleWakeCatchup,
        );

        let wake_win_enabled = state.settings.check_time_at_startup_after_sleep;
        draw_text(
            rt,
            res,
            &s.time_wake_window_label,
            &res.fmt_caption,
            &layout.time_wake_window_label_rect,
            if wake_win_enabled {
                sec_brush
            } else {
                muted_brush
            },
        );
        let wake_win_val = format!("{}m", state.settings.wake_catchup_window_minutes);
        draw_stepper_control_enabled(
            rt,
            res,
            brushes,
            palette,
            &StepperSpec {
                minus_rect: layout.time_wake_window_minus,
                val_rect: stepper_val_rect(
                    layout.time_wake_window_minus,
                    layout.time_wake_window_plus,
                ),
                plus_rect: layout.time_wake_window_plus,
                value: &wake_win_val,
                val_fmt: &res.fmt_badge,
                val_brush: if wake_win_enabled {
                    text_brush
                } else {
                    muted_brush
                },
                minus_hovered: wake_win_enabled
                    && state.hovered == SettingsHit::TimeWakeWindowMinus,
                plus_hovered: wake_win_enabled && state.hovered == SettingsHit::TimeWakeWindowPlus,
            },
            wake_win_enabled,
        );

        draw_text(
            rt,
            res,
            &s.time_pause_fs_label,
            &res.fmt_caption,
            &layout.time_pause_fs_label_rect,
            sec_brush,
        );
        draw_toggle(
            rt,
            brushes,
            palette,
            layout.time_pause_fs_toggle,
            state.settings.pause_automation_in_fullscreen,
            state.hovered == SettingsHit::TimeTogglePauseFullscreen,
        );

        let prio_lbl = match state.settings.automation_priority {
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
        draw_text(
            rt,
            res,
            &s.time_sensor_mode_label,
            &res.fmt_caption,
            &layout.time_priority_label_rect,
            sec_brush,
        );
        draw_text(
            rt,
            res,
            &s.time_priority_hint,
            &res.fmt_caption,
            &layout.time_priority_hint_rect,
            muted_brush,
        );
        draw_segment_button_ex(
            rt,
            res,
            brushes,
            palette,
            layout.time_priority_btn,
            prio_lbl,
            true,
            state.hovered == SettingsHit::TimePriorityCycle,
            state.pressed == SettingsHit::TimePriorityCycle,
        );

        // Idle Detection card
        let idle_enabled = state.settings.idle_detection_enabled;
        let idle_label_brush = if idle_enabled { sec_brush } else { muted_brush };
        draw_card_bg(rt, brushes, palette, layout.time_idle_card);
        draw_text(
            rt,
            res,
            &s.time_idle_title,
            &res.fmt_body_semibold,
            &layout.time_idle_title_rect,
            text_brush,
        );
        draw_text(
            rt,
            res,
            &s.time_idle_enable_label,
            &res.fmt_caption,
            &layout.time_idle_enable_label_rect,
            sec_brush,
        );
        draw_toggle(
            rt,
            brushes,
            palette,
            layout.time_idle_enable_toggle,
            idle_enabled,
            state.hovered == SettingsHit::TimeToggleIdleDetection,
        );

        draw_text(
            rt,
            res,
            &s.time_idle_timeout_label,
            &res.fmt_caption,
            &layout.time_idle_timeout_label_rect,
            idle_label_brush,
        );
        let idle_timeout_val = format!("{}m", state.settings.idle_timeout_minutes);
        draw_stepper_control_enabled(
            rt,
            res,
            brushes,
            palette,
            &StepperSpec {
                minus_rect: layout.time_idle_timeout_minus,
                val_rect: stepper_val_rect(
                    layout.time_idle_timeout_minus,
                    layout.time_idle_timeout_plus,
                ),
                plus_rect: layout.time_idle_timeout_plus,
                value: &idle_timeout_val,
                val_fmt: &res.fmt_badge,
                val_brush: if idle_enabled {
                    text_brush
                } else {
                    muted_brush
                },
                minus_hovered: idle_enabled && state.hovered == SettingsHit::TimeIdleTimeoutMinus,
                plus_hovered: idle_enabled && state.hovered == SettingsHit::TimeIdleTimeoutPlus,
            },
            idle_enabled,
        );

        draw_text(
            rt,
            res,
            &s.time_idle_bright_label,
            &res.fmt_caption,
            &layout.time_idle_bright_label_rect,
            idle_label_brush,
        );
        let idle_bright_val = format!("{}%", state.settings.idle_brightness);
        draw_stepper_control_enabled(
            rt,
            res,
            brushes,
            palette,
            &StepperSpec {
                minus_rect: layout.time_idle_bright_minus,
                val_rect: stepper_val_rect(
                    layout.time_idle_bright_minus,
                    layout.time_idle_bright_plus,
                ),
                plus_rect: layout.time_idle_bright_plus,
                value: &idle_bright_val,
                val_fmt: &res.fmt_badge,
                val_brush: if idle_enabled {
                    text_brush
                } else {
                    muted_brush
                },
                minus_hovered: idle_enabled
                    && state.hovered == SettingsHit::TimeIdleBrightnessMinus,
                plus_hovered: idle_enabled && state.hovered == SettingsHit::TimeIdleBrightnessPlus,
            },
            idle_enabled,
        );

        draw_text(
            rt,
            res,
            &s.time_idle_fs_label,
            &res.fmt_caption,
            &layout.time_idle_fs_label_rect,
            idle_label_brush,
        );
        draw_toggle_enabled(
            rt,
            brushes,
            palette,
            layout.time_idle_fs_toggle,
            state.settings.idle_block_fullscreen,
            idle_enabled && state.hovered == SettingsHit::TimeToggleIdleBlockFullscreen,
            idle_enabled,
        );

        draw_text(
            rt,
            res,
            &s.time_idle_media_label,
            &res.fmt_caption,
            &layout.time_idle_media_label_rect,
            idle_label_brush,
        );
        draw_toggle_enabled(
            rt,
            brushes,
            palette,
            layout.time_idle_media_toggle,
            state.settings.idle_block_media,
            idle_enabled && state.hovered == SettingsHit::TimeToggleIdleBlockMedia,
            idle_enabled,
        );

        rt.PopAxisAlignedClip();

        draw_scrollbar(
            rt,
            brushes,
            palette,
            layout.viewport,
            layout.scroll_y,
            layout.max_scroll,
            layout.is_rtl,
        );
    }
}

pub fn hotkey_action_label<'a>(action: &'a str, s: &'a PanelStrings) -> &'a str {
    match action {
        "brightness_up" => s.hotkey_action_up_label.as_ref(),
        "brightness_down" => s.hotkey_action_down_label.as_ref(),
        "set_brightness" => s.hotkey_action_set_label.as_ref(),
        "cycle_brightness" => s.hotkey_action_cycle_label.as_ref(),
        "toggle_panel" => s.hotkey_action_toggle_panel_label.as_ref(),
        "turn_off_displays" => s.hotkey_action_displays_off_label.as_ref(),
        "contrast_up" => s.hotkey_action_contrast_up_label.as_ref(),
        "contrast_down" => s.hotkey_action_contrast_down_label.as_ref(),
        "volume_up" => s.hotkey_action_volume_up_label.as_ref(),
        "volume_down" => s.hotkey_action_volume_down_label.as_ref(),
        "toggle_mute" => s.hotkey_action_toggle_mute_label.as_ref(),
        "set_input" => s.hotkey_action_set_input_label.as_ref(),
        "cycle_input" => s.hotkey_action_cycle_input_label.as_ref(),
        "set_vcp" => s.hotkey_action_set_vcp_label.as_ref(),
        other => other,
    }
}

fn format_cycle_presets_compact(presets: &[u8]) -> String {
    if presets.is_empty() {
        return "25/50/75/100".to_string();
    }
    presets
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("/")
}

unsafe fn draw_tab_hotkeys(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    state: &SettingsRenderState<'_>,
    layout: &SettingsLayout,
    tab_brushes: TabBrushes<'_>,
) {
    unsafe {
        let TabBrushes {
            text: text_brush,
            sec: sec_brush,
            muted: muted_brush,
        } = tab_brushes;
        let s = state.strings;

        rt.PushAxisAlignedClip(&layout.viewport, D2D1_ANTIALIAS_MODE_ALIASED);

        draw_text(
            rt,
            res,
            &s.hotkeys_break_linked_label,
            &res.fmt_body,
            &row_label_rect(
                layout.content_left,
                layout.content_right,
                layout.toggle_hotkeys_break_linked,
                layout.is_rtl,
                3.0,
            ),
            text_brush,
        );
        draw_toggle(
            rt,
            brushes,
            palette,
            layout.toggle_hotkeys_break_linked,
            state.settings.hotkeys_break_linked_levels,
            state.hovered == SettingsHit::ToggleHotkeysBreakLinked,
        );

        if state.settings.hotkeys.is_empty() && state.pending_hotkey_draft.is_none() {
            let empty_top = layout.toggle_hotkeys_break_linked.bottom + 14.0;
            draw_card_bg(
                rt,
                brushes,
                palette,
                rect(
                    layout.content_left,
                    empty_top,
                    layout.content_right,
                    empty_top + 76.0,
                ),
            );
            draw_text(
                rt,
                res,
                &s.default_hotkeys_title,
                &res.fmt_body_semibold,
                &rect(
                    layout.content_left + 14.0,
                    empty_top + 12.0,
                    layout.content_right - 14.0,
                    empty_top + 36.0,
                ),
                text_brush,
            );
            draw_text(
                rt,
                res,
                &s.default_hotkeys_desc,
                &res.fmt_caption,
                &rect(
                    layout.content_left + 14.0,
                    empty_top + 36.0,
                    layout.content_right - 14.0,
                    empty_top + 70.0,
                ),
                muted_brush,
            );
        } else {
            for (i, row_l) in layout.hotkey_rows.iter().enumerate() {
                let Some(hk) = state.settings.hotkeys.get(i).or_else(|| {
                    (i == state.settings.hotkeys.len())
                        .then_some(state.pending_hotkey_draft)
                        .flatten()
                }) else {
                    break;
                };
                if row_l.row.bottom < layout.viewport.top || row_l.row.top > layout.viewport.bottom
                {
                    continue;
                }
                let is_capturing = state.capturing_hotkey == Some(i);
                let status = state
                    .hotkey_statuses
                    .get(i)
                    .copied()
                    .unwrap_or(HotkeyRegStatus::Registered);
                let conflict_msg = if is_capturing {
                    None
                } else {
                    status.warning_text()
                };

                draw_card_bg(rt, brushes, palette, row_l.row);
                if conflict_msg.is_some()
                    && let Some(wb) = brushes.get(rt, with_alpha(palette.status_warn, 0.72))
                {
                    rt.DrawRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: row_l.row,
                            radiusX: 6.0,
                            radiusY: 6.0,
                        },
                        &wb,
                        1.0,
                        None,
                    );
                }

                let name_draw_rect = if is_capturing {
                    &row_l.name_capture_rect
                } else {
                    &row_l.name_rect
                };
                draw_text(
                    rt,
                    res,
                    &hk.name,
                    &res.fmt_body_semibold,
                    name_draw_rect,
                    text_brush,
                );

                if is_capturing {
                    draw_text(
                        rt,
                        res,
                        &s.hotkey_esc_cancel_label,
                        &res.fmt_caption,
                        &row_l.cancel_hint_rect,
                        muted_brush,
                    );
                }

                // Interactive accelerator badge
                let badge_hovered = state.hovered == SettingsHit::HotkeyBadge(i);
                let badge_rr = D2D1_ROUNDED_RECT {
                    rect: row_l.badge_rect,
                    radiusX: 4.0,
                    radiusY: 4.0,
                };
                if is_capturing {
                    let outer_rr = D2D1_ROUNDED_RECT {
                        rect: rect(
                            row_l.badge_rect.left - 2.0,
                            row_l.badge_rect.top - 2.0,
                            row_l.badge_rect.right + 2.0,
                            row_l.badge_rect.bottom + 2.0,
                        ),
                        radiusX: 6.0,
                        radiusY: 6.0,
                    };
                    if let Some(ring_b) = brushes.get(rt, palette.hotkey_ring_border) {
                        rt.DrawRoundedRectangle(&outer_rr, &ring_b, 2.0, None);
                    }
                }
                if let Some(bg) = brushes.get(rt, palette.badge_bg) {
                    rt.FillRoundedRectangle(&badge_rr, &bg);
                }
                let badge_border_col = if is_capturing {
                    palette.hotkey_ring_border
                } else if conflict_msg.is_some() {
                    palette.status_warn_border
                } else if badge_hovered {
                    palette.hotkey_ring_border
                } else {
                    palette.button_border
                };
                if let Some(bb) = brushes.get(rt, badge_border_col) {
                    rt.DrawRoundedRectangle(
                        &badge_rr,
                        &bb,
                        if is_capturing { 1.5 } else { 1.0 },
                        None,
                    );
                }
                let badge_text = if is_capturing {
                    s.hotkey_press_keys_hint.as_ref()
                } else if hk.accelerator.trim().is_empty() {
                    s.hotkey_click_to_bind_label.as_ref()
                } else {
                    hk.accelerator.as_str()
                };
                let badge_text_brush = if is_capturing {
                    brushes
                        .get(rt, palette.accent_text)
                        .unwrap_or_else(|| text_brush.clone())
                } else if conflict_msg.is_some() {
                    brushes
                        .get(rt, palette.status_warn)
                        .unwrap_or_else(|| text_brush.clone())
                } else if !hk.enabled || hk.accelerator.trim().is_empty() {
                    muted_brush.clone()
                } else {
                    text_brush.clone()
                };
                draw_text(
                    rt,
                    res,
                    badge_text,
                    &res.fmt_badge,
                    &row_l.badge_rect,
                    &badge_text_brush,
                );

                draw_toggle(
                    rt,
                    brushes,
                    palette,
                    row_l.toggle,
                    hk.enabled,
                    state.hovered == SettingsHit::HotkeyToggle(i),
                );
                draw_segment_button_ex(
                    rt,
                    res,
                    brushes,
                    palette,
                    row_l.remove_btn,
                    "×",
                    false,
                    state.hovered == SettingsHit::HotkeyRemove(i),
                    state.pressed == SettingsHit::HotkeyRemove(i),
                );

                // Second line: inline action, target monitor, and preset controls
                draw_segment_button_ex(
                    rt,
                    res,
                    brushes,
                    palette,
                    row_l.action_btn,
                    hotkey_action_label(&hk.action, s),
                    false,
                    state.hovered == SettingsHit::HotkeyCycleAction(i),
                    state.pressed == SettingsHit::HotkeyCycleAction(i),
                );

                if hotkey_action_has_target(&hk.action) {
                    let target_lbl: Cow<'_, str> = match hk.target_monitor.as_deref() {
                        None => Cow::Borrowed(s.all_displays_label.as_ref()),
                        Some(ACTIVE_MONITOR_TARGET) => {
                            Cow::Borrowed(s.active_monitor_label.as_ref())
                        }
                        Some(key) => {
                            if let Some(m) =
                                state.monitors.iter().find(|m| m.key == key || m.id == key)
                            {
                                Cow::Borrowed(monitor_display_name(m, state.settings))
                            } else {
                                Cow::Borrowed(key)
                            }
                        }
                    };
                    draw_segment_button_ex(
                        rt,
                        res,
                        brushes,
                        palette,
                        row_l.target_btn,
                        &target_lbl,
                        hk.target_monitor.is_some(),
                        state.hovered == SettingsHit::HotkeyCycleTarget(i),
                        state.pressed == SettingsHit::HotkeyCycleTarget(i),
                    );
                }

                if hotkey_action_has_preset(&hk.action) {
                    let preset_text = match hk.action.as_str() {
                        "set_brightness" => format!("{}%", hk.brightness_value.min(100)),
                        "set_input" => format_input_source_short(hk.input_code.unwrap_or(0x11)),
                        "set_vcp" => format!(
                            "0x{:02X}={}",
                            hk.vcp_code.unwrap_or(0x12),
                            hk.vcp_value.unwrap_or(50)
                        ),
                        _ => format_cycle_presets_compact(&hk.cycle_presets),
                    };
                    let preset_val_brush = if hk.action == "set_vcp"
                        && state.hovered == SettingsHit::HotkeyEditVcp(i)
                    {
                        brushes
                            .get(rt, palette.accent_text)
                            .unwrap_or_else(|| sec_brush.clone())
                    } else {
                        sec_brush.clone()
                    };
                    draw_stepper_control(
                        rt,
                        res,
                        brushes,
                        palette,
                        &StepperSpec {
                            minus_rect: row_l.preset_minus,
                            val_rect: row_l.preset_val,
                            plus_rect: row_l.preset_plus,
                            value: &preset_text,
                            val_fmt: &res.fmt_badge,
                            val_brush: &preset_val_brush,
                            minus_hovered: state.hovered == SettingsHit::HotkeyPresetMinus(i),
                            plus_hovered: state.hovered == SettingsHit::HotkeyPresetPlus(i),
                        },
                    );
                }

                // Inline conflict warning strip beneath the row controls
                if let Some(warn_msg) = conflict_msg {
                    if let Some(div_b) = brushes.get(rt, with_alpha(palette.divider, 0.6)) {
                        rt.DrawLine(
                            D2D_POINT_2F {
                                x: row_l.row.left + 12.0,
                                y: row_l.conflict_div_y,
                            },
                            D2D_POINT_2F {
                                x: row_l.row.right - 12.0,
                                y: row_l.conflict_div_y,
                            },
                            &div_b,
                            1.0,
                            None,
                        );
                    }
                    let warn_brush = brushes
                        .get(rt, palette.status_warn)
                        .unwrap_or_else(|| text_brush.clone());
                    draw_text(
                        rt,
                        res,
                        warn_msg,
                        &res.fmt_caption,
                        &row_l.conflict_text_rect,
                        &warn_brush,
                    );
                }
            }
        }

        rt.PopAxisAlignedClip();

        draw_scrollbar(
            rt,
            brushes,
            palette,
            layout.viewport,
            layout.scroll_y,
            layout.max_scroll,
            layout.is_rtl,
        );

        // Pinned footer divider and controls
        if let Some(div_b) = brushes.get(rt, palette.divider) {
            rt.DrawLine(
                D2D_POINT_2F {
                    x: layout.content_left,
                    y: layout.viewport.bottom + 2.0,
                },
                D2D_POINT_2F {
                    x: layout.content_right,
                    y: layout.viewport.bottom + 2.0,
                },
                &div_b,
                1.0,
                None,
            );
        }

        draw_segment_button_ex(
            rt,
            res,
            brushes,
            palette,
            layout.hotkey_add_btn,
            &s.add_hotkey_label,
            false,
            state.hovered == SettingsHit::HotkeyAdd,
            state.pressed == SettingsHit::HotkeyAdd,
        );
        draw_text(
            rt,
            res,
            &s.hotkey_step_label,
            &res.fmt_caption,
            &layout.hotkey_step_label_rect,
            sec_brush,
        );
        let hotkey_step_val = format!("{}%", state.settings.hotkey_percent);
        draw_stepper_control(
            rt,
            res,
            brushes,
            palette,
            &StepperSpec {
                minus_rect: layout.hotkey_step_minus,
                val_rect: stepper_val_rect(layout.hotkey_step_minus, layout.hotkey_step_plus),
                plus_rect: layout.hotkey_step_plus,
                value: &hotkey_step_val,
                val_fmt: &res.fmt_button,
                val_brush: text_brush,
                minus_hovered: state.hovered == SettingsHit::HotkeyStepMinus,
                plus_hovered: state.hovered == SettingsHit::HotkeyStepPlus,
            },
        );
    }
}

unsafe fn draw_tab_sensor(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    state: &SettingsRenderState<'_>,
    layout: &SettingsLayout,
    tab_brushes: TabBrushes<'_>,
) {
    unsafe {
        let TabBrushes {
            text: text_brush,
            sec: sec_brush,
            muted: muted_brush,
        } = tab_brushes;
        let cl = layout.content_left;
        let cr = layout.content_right;
        let is_rtl = layout.is_rtl;
        let cfg = &state.settings.light_sensor;
        let s = state.strings;

        rt.PushAxisAlignedClip(&layout.viewport, D2D1_ANTIALIAS_MODE_ALIASED);

        draw_text(
            rt,
            res,
            &s.enable_sensor_label,
            &res.fmt_body,
            &row_label_rect(cl, cr, layout.toggle_light_sensor, is_rtl, 3.0),
            text_brush,
        );
        draw_toggle(
            rt,
            brushes,
            palette,
            layout.toggle_light_sensor,
            cfg.enabled,
            state.hovered == SettingsHit::ToggleLightSensor,
        );

        let is_fake = cfg.source.eq_ignore_ascii_case("fake");
        let seg_ctx = SegmentRowCtx {
            rt,
            res,
            palette,
            text_brush,
            content_left: cl,
            content_right: cr,
            is_rtl,
            hovered: state.hovered,
            pressed: state.pressed,
        };
        draw_labeled_segment_row(
            &seg_ctx,
            brushes,
            &s.sensor_source_label,
            &[
                (
                    layout.sensor_source_btns[0],
                    s.sensor_windows_label.as_ref(),
                    !is_fake,
                    SettingsHit::SensorSourceWindows,
                ),
                (
                    layout.sensor_source_btns[1],
                    s.sensor_fake_label.as_ref(),
                    is_fake,
                    SettingsHit::SensorSourceFake,
                ),
            ],
        );

        // Interactive stepper grid for Lux / Brightness range (2x2 or stacked on narrow viewports)
        let mut draw_stepper = |label: &str,
                                lbl_rect: D2D_RECT_F,
                                m_r: D2D_RECT_F,
                                p_r: D2D_RECT_F,
                                val: String,
                                mh: SettingsHit,
                                ph: SettingsHit| {
            draw_text(rt, res, label, &res.fmt_caption, &lbl_rect, sec_brush);
            draw_stepper_control(
                rt,
                res,
                brushes,
                palette,
                &StepperSpec {
                    minus_rect: m_r,
                    val_rect: stepper_val_rect(m_r, p_r),
                    plus_rect: p_r,
                    value: &val,
                    val_fmt: &res.fmt_button,
                    val_brush: text_brush,
                    minus_hovered: state.hovered == mh,
                    plus_hovered: state.hovered == ph,
                },
            );
        };
        draw_stepper(
            &s.min_lux_label,
            layout.sensor_min_lux_label_rect,
            layout.sensor_min_lux_minus,
            layout.sensor_min_lux_plus,
            format!("{:.0}", cfg.min_lux),
            SettingsHit::SensorMinLuxMinus,
            SettingsHit::SensorMinLuxPlus,
        );
        draw_stepper(
            &s.max_lux_label,
            layout.sensor_max_lux_label_rect,
            layout.sensor_max_lux_minus,
            layout.sensor_max_lux_plus,
            format!("{:.0}", cfg.max_lux),
            SettingsHit::SensorMaxLuxMinus,
            SettingsHit::SensorMaxLuxPlus,
        );
        draw_stepper(
            &s.min_bright_label,
            layout.sensor_min_bright_label_rect,
            layout.sensor_min_bright_minus,
            layout.sensor_min_bright_plus,
            format!("{}%", cfg.min_brightness),
            SettingsHit::SensorMinBrightMinus,
            SettingsHit::SensorMinBrightPlus,
        );
        draw_stepper(
            &s.max_bright_label,
            layout.sensor_max_bright_label_rect,
            layout.sensor_max_bright_minus,
            layout.sensor_max_bright_plus,
            format!("{}%", cfg.max_brightness),
            SettingsHit::SensorMaxBrightMinus,
            SettingsHit::SensorMaxBrightPlus,
        );

        let ts = layout.text_scale.clamp(1.0, 2.25);
        let card_top = layout.sensor_max_bright_minus.bottom + 14.0;
        let card = rect(cl, card_top, cr, card_top + layout.sensor_card_h);
        draw_card_bg(rt, brushes, palette, card);
        let reading_line =
            format_sensor_reading_line(state.current_lux, state.current_sensor_error, s);
        let poll_summary = format_sensor_polling_summary(cfg, s);
        let (reading_top, reading_bot, poll_top, poll_bot, gy, axis_h) = if ts <= 1.001 {
            (
                card.top + 10.0,
                card.top + 34.0,
                card.top + 32.0,
                card.top + 54.0,
                card.top + 64.0,
                18.0,
            )
        } else {
            let rh = (24.0 * ts).ceil();
            let ph = (22.0 * ts).ceil();
            let ah = (18.0 * ts).ceil();
            let r_top = card.top + 10.0;
            let r_bot = r_top + rh;
            let p_top = r_bot;
            let p_bot = p_top + ph;
            (r_top, r_bot, p_top, p_bot, p_bot + 10.0, ah)
        };
        draw_text(
            rt,
            res,
            &reading_line,
            &res.fmt_body_semibold,
            &rect(
                card.left + 14.0,
                reading_top,
                card.right - 14.0,
                reading_bot,
            ),
            text_brush,
        );
        draw_text(
            rt,
            res,
            &poll_summary,
            &res.fmt_caption,
            &rect(card.left + 14.0, poll_top, card.right - 14.0, poll_bot),
            muted_brush,
        );

        // Mini curve sparkline
        let gx = card.left + 20.0;
        let gw = (card.right - card.left) - 40.0;
        let gh = 74.0;
        if let Some(axis) = brushes.get(rt, palette.divider) {
            rt.DrawLine(
                D2D_POINT_2F { x: gx, y: gy + gh },
                D2D_POINT_2F {
                    x: gx + gw,
                    y: gy + gh,
                },
                &axis,
                1.0,
                None,
            );
            rt.DrawLine(
                D2D_POINT_2F { x: gx, y: gy },
                D2D_POINT_2F { x: gx, y: gy + gh },
                &axis,
                1.0,
                None,
            );
        }
        let preview_points = tt_automation::light_sensor::build_curve_preview_points(
            &cfg.curve,
            cfg.min_lux,
            cfg.max_lux,
            cfg.min_brightness,
            cfg.max_brightness,
        );
        let max_lux = preview_points
            .last()
            .map(|(l, _)| *l)
            .unwrap_or(cfg.max_lux)
            .max(cfg.max_lux)
            .max(1.0);
        if preview_points.len() >= 2
            && let Some(accent) = brushes.get(rt, palette.accent_fill)
        {
            let mut prev: Option<D2D_POINT_2F> = None;
            for (lux, pct) in &preview_points {
                let x = gx + ((*lux / max_lux).clamp(0.0, 1.0) as f32) * gw;
                let y = gy + gh - ((*pct as f32 / 100.0).clamp(0.0, 1.0)) * gh;
                let pt = D2D_POINT_2F { x, y };
                if let Some(p) = prev {
                    rt.DrawLine(p, pt, &accent, 2.0, Some(&res.round_stroke));
                }
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: pt,
                        radiusX: 3.5,
                        radiusY: 3.5,
                    },
                    &accent,
                );
                prev = Some(pt);
            }
        }
        let axis_w = (60.0 * ts).round().min(gw * 0.45);
        let axis_max_w = (80.0 * ts).round().min(gw * 0.5);
        draw_text(
            rt,
            res,
            "0 lux",
            &res.fmt_caption,
            &rect(gx, gy + gh + 2.0, gx + axis_w, gy + gh + 2.0 + axis_h),
            sec_brush,
        );
        draw_text(
            rt,
            res,
            &format!("{max_lux:.0} lux"),
            &res.fmt_overlay_val,
            &rect(
                gx + gw - axis_max_w,
                gy + gh + 2.0,
                gx + gw,
                gy + gh + 2.0 + axis_h,
            ),
            sec_brush,
        );

        rt.PopAxisAlignedClip();
        draw_scrollbar(
            rt,
            brushes,
            palette,
            layout.viewport,
            layout.scroll_y,
            layout.max_scroll,
            is_rtl,
        );
    }
}

unsafe fn draw_tab_about(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    state: &SettingsRenderState<'_>,
    layout: &SettingsLayout,
    tab_brushes: TabBrushes<'_>,
) {
    unsafe {
        let TabBrushes {
            text: text_brush,
            sec: sec_brush,
            muted: muted_brush,
        } = tab_brushes;
        let cl = layout.content_left;
        let cr = layout.content_right;
        let is_rtl = layout.is_rtl;
        let s = state.strings;
        let upd = &state.update;

        rt.PushAxisAlignedClip(&layout.viewport, D2D1_ANTIALIAS_MODE_ALIASED);

        let ts = layout.text_scale.clamp(1.0, 2.25);
        let y0 = layout.about_card_rect.top;
        // Identity + CalVer + active storage path + clickable links + Show Intro Guide button
        let about_card = layout.about_card_rect;
        draw_card_bg(rt, brushes, palette, about_card);
        let (about_text_l, about_text_r) = if is_rtl {
            (layout.about_show_intro_btn.right + 12.0, cr - 14.0)
        } else {
            (cl + 14.0, layout.about_show_intro_btn.left - 12.0)
        };
        let (ab_title_bot, ab_sub_top, ab_sub_bot, ab_stor_top, ab_stor_bot) = if ts <= 1.001 {
            (y0 + 34.0, y0 + 34.0, y0 + 54.0, y0 + 52.0, y0 + 70.0)
        } else {
            let th = (24.0 * ts).ceil();
            let sh = (20.0 * ts).ceil();
            let sth = (18.0 * ts).ceil();
            let tb = y0 + 10.0 + th;
            let sb = tb + sh;
            (tb, tb, sb, sb, sb + sth)
        };
        draw_text(
            rt,
            res,
            &format!("Twinkle Tray RS  v{}", upd.app_version),
            &res.fmt_body_semibold,
            &rect(about_text_l, y0 + 10.0, about_text_r, ab_title_bot),
            text_brush,
        );
        draw_segment_button_ex(
            rt,
            res,
            brushes,
            palette,
            layout.about_show_intro_btn,
            &s.about_show_intro_label,
            false,
            state.hovered == SettingsHit::AboutShowIntro,
            state.pressed == SettingsHit::AboutShowIntro,
        );
        draw_text(
            rt,
            res,
            &s.about_subtitle,
            &res.fmt_caption,
            &rect(cl + 14.0, ab_sub_top, cr - 14.0, ab_sub_bot),
            sec_brush,
        );
        let storage_line = if upd.storage_path.is_empty() {
            format!("{}: AppData", s.storage_label)
        } else {
            format!("{}: {}", s.storage_label, upd.storage_path)
        };
        draw_text(
            rt,
            res,
            &storage_line,
            &res.fmt_caption,
            &rect(cl + 14.0, ab_stor_top, cr - 14.0, ab_stor_bot),
            muted_brush,
        );
        draw_link_button(
            rt,
            res,
            brushes,
            palette,
            layout.about_github_link,
            "github.com/ID-VerNe/twinkle-tray-rs",
            state.hovered == SettingsHit::AboutGitHubLink,
            false,
        );
        draw_link_button(
            rt,
            res,
            brushes,
            palette,
            layout.about_troubleshoot_link,
            &s.troubleshooting_link_label,
            state.hovered == SettingsHit::AboutTroubleshootingLink,
            false,
        );

        // Software Updates card (anchored around scrolled update_btn)
        let upd_top = layout.update_btn.top - 20.0;
        let upd_card = rect(cl, upd_top, cr, upd_top + layout.updates_card_h);
        draw_card_bg(rt, brushes, palette, upd_card);
        let (upd_text_l, upd_text_r) = if is_rtl {
            (layout.update_btn.right + 12.0, cr - 14.0)
        } else {
            (cl + 14.0, layout.update_btn.left - 12.0)
        };
        let (upd_title_bot, upd_status_bot, upd_bar_top) = if ts <= 1.001 {
            (upd_top + 32.0, upd_top + 54.0, upd_top + 66.0)
        } else {
            let th = (22.0 * ts).ceil();
            let sh = (22.0 * ts).ceil();
            let tb = upd_top + 10.0 + th;
            let sb = tb + sh;
            (tb, sb, (sb + 12.0).min(upd_card.bottom - 14.0))
        };
        draw_text(
            rt,
            res,
            &s.updates_title,
            &res.fmt_body_semibold,
            &rect(upd_text_l, upd_top + 10.0, upd_text_r, upd_title_bot),
            text_brush,
        );
        draw_text(
            rt,
            res,
            upd.status_text,
            &res.fmt_caption,
            &rect(upd_text_l, upd_title_bot, upd_text_r, upd_status_bot),
            sec_brush,
        );

        // Update button (muted visual when disabled)
        let btn_hovered = upd.action_enabled && state.hovered == SettingsHit::CheckOrApplyUpdate;
        draw_segment_button(
            rt,
            res,
            brushes,
            palette,
            layout.update_btn,
            upd.button_label,
            upd.action_enabled
                && upd.progress.is_none()
                && upd.button_label != s.check_updates_label.as_ref(),
            btn_hovered,
        );

        if let Some(pct) = upd.progress {
            let bar_r = rect(cl + 14.0, upd_bar_top, cr - 14.0, upd_bar_top + 6.0);
            let frac = (pct.min(100) as f32) / 100.0;
            draw_progress_bar(rt, brushes, palette, bar_r, frac, 3.0);
        }

        // Live memory card
        let mem_top = upd_card.bottom + 12.0;
        let mem_card = rect(cl, mem_top, cr, mem_top + layout.memory_card_h);
        draw_card_bg(rt, brushes, palette, mem_card);
        let (
            mem_title_bot,
            mem_ui_top,
            mem_ui_bot,
            mem_wk_bot,
            mem_tot_top,
            mem_tot_bot,
            mem_bar_top,
        ) = if ts <= 1.001 {
            (
                mem_top + 36.0,
                mem_top + 42.0,
                mem_top + 62.0,
                mem_top + 82.0,
                mem_top + 86.0,
                mem_top + 108.0,
                mem_top + 114.0,
            )
        } else {
            let th = (24.0 * ts).ceil();
            let lh = (20.0 * ts).ceil();
            let toth = (22.0 * ts).ceil();
            let tb = mem_top + 12.0 + th;
            let ut = tb + 6.0;
            let ub = ut + lh;
            let wb = ub + lh;
            let tt = wb + 4.0;
            let tbot = tt + toth;
            let bt = (tbot + 6.0).min(mem_card.bottom - 14.0);
            (tb, ut, ub, wb, tt, tbot, bt)
        };
        draw_text(
            rt,
            res,
            &s.memory_title,
            &res.fmt_body_semibold,
            &rect(cl + 14.0, mem_top + 12.0, cr - 14.0, mem_title_bot),
            text_brush,
        );

        let worker_ws = state.worker_mem.map(|m| m.working_set_mb).unwrap_or(0.0);
        let worker_priv = state.worker_mem.map(|m| m.private_mb).unwrap_or(0.0);
        let total_ws = state.self_mem.working_set_mb + worker_ws;

        let ui_line = format!(
            "{}:   {:.2} {}  ·  {:.2} {}",
            s.mem_ui_label,
            state.self_mem.working_set_mb,
            s.mem_ws_unit,
            state.self_mem.private_mb,
            s.mem_private_unit
        );
        let worker_line = if state.worker_mem.is_some() {
            format!(
                "{}:    {:.2} {}  ·  {:.2} {}",
                s.mem_worker_label, worker_ws, s.mem_ws_unit, worker_priv, s.mem_private_unit
            )
        } else {
            let status = match state.worker_status {
                WorkerStatus::Mock => s.worker_mock_label.as_ref(),
                WorkerStatus::Connecting => s.worker_connecting_label.as_ref(),
                _ => s.unavailable_label.as_ref(),
            };
            format!("{}:    {status}", s.mem_worker_label)
        };
        let total_line = format!("{}:   {:.2} {}", s.mem_total_label, total_ws, s.mem_ws_unit);

        draw_text(
            rt,
            res,
            &ui_line,
            &res.fmt_caption,
            &rect(cl + 14.0, mem_ui_top, cr - 14.0, mem_ui_bot),
            sec_brush,
        );
        draw_text(
            rt,
            res,
            &worker_line,
            &res.fmt_caption,
            &rect(cl + 14.0, mem_ui_bot, cr - 14.0, mem_wk_bot),
            sec_brush,
        );
        draw_text(
            rt,
            res,
            &total_line,
            &res.fmt_body_semibold,
            &rect(cl + 14.0, mem_tot_top, cr - 14.0, mem_tot_bot),
            text_brush,
        );

        // Visual memory bar relative to 64 MB budget
        let bar_r = rect(cl + 14.0, mem_bar_top, cr - 14.0, mem_bar_top + 8.0);
        let budget = 64.0f32;
        let frac = (total_ws / budget).clamp(0.02, 1.0);
        draw_progress_bar(rt, brushes, palette, bar_r, frac, 4.0);

        rt.PopAxisAlignedClip();
        draw_scrollbar(
            rt,
            brushes,
            palette,
            layout.viewport,
            layout.scroll_y,
            layout.max_scroll,
            is_rtl,
        );
    }
}

unsafe fn draw_card_bg(
    rt: &ID2D1RenderTarget,
    brushes: &mut BrushCache,
    palette: &Palette,
    card_rect: D2D_RECT_F,
) {
    unsafe {
        let rr = D2D1_ROUNDED_RECT {
            rect: card_rect,
            radiusX: 6.0,
            radiusY: 6.0,
        };
        if let Some(card_bg) = brushes.get(rt, palette.card_bg) {
            rt.FillRoundedRectangle(&rr, &card_bg);
        }
        if let Some(border) = brushes.get(rt, palette.button_border) {
            rt.DrawRoundedRectangle(&rr, &border, 1.0, None);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_link_button(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    r: D2D_RECT_F,
    label: &str,
    hovered: bool,
    centered: bool,
) {
    unsafe {
        if hovered && let Some(bg) = brushes.get(rt, palette.row_hover_bg) {
            let rr = D2D1_ROUNDED_RECT {
                rect: r,
                radiusX: 4.0,
                radiusY: 4.0,
            };
            rt.FillRoundedRectangle(&rr, &bg);
        }
        let color = if hovered {
            palette.link_hover_fg
        } else {
            palette.accent_text
        };
        if let Some(fg) = brushes.get(rt, color) {
            let text_r = rect(r.left + 4.0, r.top, r.right - 4.0, r.bottom);
            if centered {
                let _ = res
                    .fmt_caption
                    .SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
                draw_text(rt, res, label, &res.fmt_caption, &text_r, &fg);
                let _ = res
                    .fmt_caption
                    .SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            } else {
                draw_text(rt, res, label, &res.fmt_caption, &text_r, &fg);
            }
            // Non-color indicator: underline link text so links are identifiable without color alone.
            let est_w = (label.chars().count() as f32 * 6.0 * res.text_scale.min(1.5))
                .min((text_r.right - text_r.left).max(20.0));
            let (ul_left, ul_right) = if centered {
                let cx = (text_r.left + text_r.right) * 0.5;
                (cx - est_w * 0.5, cx + est_w * 0.5)
            } else if res.is_rtl {
                (text_r.right - est_w, text_r.right)
            } else {
                (text_r.left, text_r.left + est_w)
            };
            let ul_y = (r.bottom - 3.5).max(r.top + 14.0);
            rt.DrawLine(
                D2D_POINT_2F {
                    x: ul_left,
                    y: ul_y,
                },
                D2D_POINT_2F {
                    x: ul_right,
                    y: ul_y,
                },
                &fg,
                if hovered { 1.3 } else { 1.0 },
                None,
            );
        }
    }
}

/// Renders the standalone First-Run Intro window with localized title/instructions,
/// a Direct2D taskbar-pinning diagram, and keyboard-accessible action buttons.
pub fn draw_intro(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    state: &IntroRenderState<'_>,
    layout: &IntroLayout,
) {
    unsafe {
        let clear = if state.backdrop_transparent {
            D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }
        } else {
            palette.window_bg_solid
        };
        rt.Clear(Some(&clear));

        let bg_color = if state.backdrop_transparent {
            palette.window_bg_backdrop
        } else {
            palette.window_bg_solid
        };
        if let Some(bg_brush) = brushes.get(rt, bg_color) {
            rt.FillRectangle(&rect(0.0, 0.0, layout.width, layout.height), &bg_brush);
        }

        // Header sun icon + title
        if let Some(accent_brush) = brushes.get(rt, palette.accent_fill) {
            draw_vector_icon(
                rt,
                res,
                layout.header_icon_center,
                11.0,
                IconKind::Sun,
                &accent_brush,
            );
        }
        if let Some(title_brush) = brushes.get(rt, palette.text_primary) {
            draw_text(
                rt,
                res,
                &state.strings.intro_title,
                &res.fmt_section_title,
                &layout.title_rect,
                &title_brush,
            );
        }

        // Instructions body
        if let Some(body_brush) = brushes.get(rt, palette.text_secondary) {
            draw_text(
                rt,
                res,
                &state.strings.intro_instructions,
                &res.fmt_body,
                &layout.instructions_rect,
                &body_brush,
            );
        }

        // Diagram card illustrating Windows tray overflow chevron -> taskbar pinning
        draw_card_bg(rt, brushes, palette, layout.diagram_card);
        draw_intro_pinning_diagram(rt, res, brushes, palette, layout);

        // Diagram caption
        if let Some(muted_brush) = brushes.get(rt, palette.text_muted) {
            let _ = res
                .fmt_caption
                .SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            draw_text(
                rt,
                res,
                &state.strings.intro_diagram_caption,
                &res.fmt_caption,
                &layout.diagram_caption_rect,
                &muted_brush,
            );
            let _ = res
                .fmt_caption
                .SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
        }

        // Action buttons
        draw_segment_button_ex(
            rt,
            res,
            brushes,
            palette,
            layout.open_panel_btn,
            &state.strings.intro_open_panel_label,
            false,
            state.hovered == IntroHit::OpenPanel,
            state.pressed == IntroHit::OpenPanel,
        );
        draw_segment_button_ex(
            rt,
            res,
            brushes,
            palette,
            layout.dismiss_btn,
            &state.strings.intro_got_it_label,
            true,
            state.hovered == IntroHit::Dismiss,
            state.pressed == IntroHit::Dismiss,
        );

        // Keyboard focus ring
        if state.show_focus_ring {
            match state.focused {
                IntroHit::OpenPanel => {
                    draw_focus_ring(rt, brushes, palette, layout.open_panel_btn, 5.0);
                }
                IntroHit::Dismiss => {
                    draw_focus_ring(rt, brushes, palette, layout.dismiss_btn, 5.0);
                }
                IntroHit::None => {}
            }
        }
    }
}

unsafe fn draw_intro_pinning_diagram(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    layout: &IntroLayout,
) {
    unsafe {
        let card = layout.diagram_card;
        let diag_top = card.top + 10.0;
        let diag_bottom = (layout.diagram_caption_rect.top - 6.0).max(diag_top + 70.0);
        let diag_left = card.left + 16.0;
        let diag_right = card.right - 16.0;
        let diag_w = (diag_right - diag_left).max(160.0);

        // Helper to map local diagram X (0..diag_w) with RTL mirroring
        let map_x = |lx: f32| -> f32 {
            if layout.is_rtl {
                diag_right - lx
            } else {
                diag_left + lx
            }
        };
        let map_rect = |lx0: f32, y0: f32, lx1: f32, y1: f32| -> D2D_RECT_F {
            let a = map_x(lx0);
            let b = map_x(lx1);
            rect(a.min(b), y0, a.max(b), y1)
        };

        // Stylized Windows taskbar strip along the bottom of the diagram area
        let taskbar_h = 28.0;
        let taskbar_top = diag_bottom - taskbar_h;
        let taskbar_r = rect(diag_left, taskbar_top, diag_right, diag_bottom);
        if let Some(tb_bg) = brushes.get(rt, palette.footer_bg_solid) {
            rt.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: taskbar_r,
                    radiusX: 5.0,
                    radiusY: 5.0,
                },
                &tb_bg,
            );
        }
        if let Some(tb_border) = brushes.get(rt, palette.border_hairline) {
            rt.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: taskbar_r,
                    radiusX: 5.0,
                    radiusY: 5.0,
                },
                &tb_border,
                1.0,
                None,
            );
        }

        // Left decorative taskbar app slots
        if let Some(slot_b) = brushes.get(rt, palette.track_bg) {
            for idx in 0..3 {
                let sx = 12.0 + idx as f32 * 22.0;
                let sr = map_rect(sx, taskbar_top + 7.0, sx + 14.0, taskbar_top + 21.0);
                rt.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: sr,
                        radiusX: 3.0,
                        radiusY: 3.0,
                    },
                    &slot_b,
                );
            }
        }

        // Right side of taskbar: overflow chevron (^), pinned sun target slot, and clock text
        let clock_r = map_rect(
            diag_w - 46.0,
            taskbar_top + 4.0,
            diag_w - 6.0,
            diag_bottom - 4.0,
        );
        if let Some(muted_b) = brushes.get(rt, palette.text_muted) {
            let _ = res
                .fmt_caption
                .SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            draw_text(rt, res, "12:00", &res.fmt_caption, &clock_r, &muted_b);
            let _ = res
                .fmt_caption
                .SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
        }

        // Pinned tray slot (destination)
        let pinned_cx = map_x(diag_w - 62.0);
        let pinned_cy = taskbar_top + taskbar_h * 0.5;
        let pinned_box = map_rect(
            diag_w - 73.0,
            taskbar_top + 3.0,
            diag_w - 51.0,
            taskbar_top + 25.0,
        );
        if let Some(subtle_b) = brushes.get(rt, palette.accent_subtle_bg) {
            rt.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: pinned_box,
                    radiusX: 4.0,
                    radiusY: 4.0,
                },
                &subtle_b,
            );
        }
        if let Some(accent_b) = brushes.get(rt, palette.accent_text) {
            rt.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: pinned_box,
                    radiusX: 4.0,
                    radiusY: 4.0,
                },
                &accent_b,
                1.4,
                None,
            );
            draw_vector_icon(
                rt,
                res,
                D2D_POINT_2F {
                    x: pinned_cx,
                    y: pinned_cy,
                },
                6.5,
                IconKind::Sun,
                &accent_b,
            );
        }

        // Overflow chevron (^) on taskbar
        let chevron_cx = map_x(diag_w - 92.0);
        let chevron_cy = taskbar_top + taskbar_h * 0.5;
        let chevron_box = map_rect(
            diag_w - 103.0,
            taskbar_top + 3.0,
            diag_w - 81.0,
            taskbar_top + 25.0,
        );
        if let Some(hover_b) = brushes.get(rt, palette.button_hover) {
            rt.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: chevron_box,
                    radiusX: 4.0,
                    radiusY: 4.0,
                },
                &hover_b,
            );
        }
        if let Some(fg_b) = brushes.get(rt, palette.button_hover_fg) {
            draw_vector_icon(
                rt,
                res,
                D2D_POINT_2F {
                    x: chevron_cx,
                    y: chevron_cy,
                },
                6.0,
                IconKind::ChevronUp,
                &fg_b,
            );
        }

        // Overflow flyout popup above the chevron
        let flyout_w = 88.0;
        let flyout_h = (taskbar_top - diag_top - 10.0).clamp(44.0, 58.0);
        let flyout_lx0 = (diag_w - 134.0).max(8.0);
        let flyout_r = map_rect(
            flyout_lx0,
            taskbar_top - 8.0 - flyout_h,
            flyout_lx0 + flyout_w,
            taskbar_top - 8.0,
        );
        if let Some(fly_bg) = brushes.get(rt, palette.window_bg_solid) {
            rt.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: flyout_r,
                    radiusX: 6.0,
                    radiusY: 6.0,
                },
                &fly_bg,
            );
        }
        if let Some(fly_border) = brushes.get(rt, palette.button_border) {
            rt.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: flyout_r,
                    radiusX: 6.0,
                    radiusY: 6.0,
                },
                &fly_border,
                1.0,
                None,
            );
        }

        // Small muted app icons inside the overflow flyout + highlighted Twinkle Tray sun icon
        let tile_y = flyout_r.top + (flyout_h - 18.0) * 0.5;
        if let Some(slot_b) = brushes.get(rt, palette.track_bg) {
            for idx in 0..2 {
                let tx = flyout_lx0 + 10.0 + idx as f32 * 24.0;
                let tr = map_rect(tx, tile_y, tx + 16.0, tile_y + 18.0);
                rt.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: tr,
                        radiusX: 3.0,
                        radiusY: 3.0,
                    },
                    &slot_b,
                );
            }
        }

        let sun_lx = flyout_lx0 + 68.0;
        let sun_cx = map_x(sun_lx);
        let sun_cy = tile_y + 9.0;
        let sun_tile = map_rect(sun_lx - 10.0, tile_y - 1.0, sun_lx + 10.0, tile_y + 19.0);
        if let Some(accent_bg) = brushes.get(rt, palette.accent_fill) {
            rt.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: sun_tile,
                    radiusX: 4.0,
                    radiusY: 4.0,
                },
                &accent_bg,
            );
        }
        if let Some(on_accent) = brushes.get(rt, palette.on_accent_fg) {
            draw_vector_icon(
                rt,
                res,
                D2D_POINT_2F {
                    x: sun_cx,
                    y: sun_cy,
                },
                6.5,
                IconKind::Sun,
                &on_accent,
            );
        }

        // Drag arrow from the sun icon inside the overflow flyout down to the pinned taskbar slot
        if let Some(accent_b) = brushes.get(rt, palette.accent_text) {
            let start = D2D_POINT_2F {
                x: sun_cx,
                y: sun_tile.bottom + 2.0,
            };
            let end = D2D_POINT_2F {
                x: pinned_cx,
                y: pinned_box.top - 2.0,
            };
            rt.DrawLine(start, end, &accent_b, 1.8, Some(&res.round_stroke));
            // Arrowhead pointing to the pinned slot
            let dx = end.x - start.x;
            let dy = end.y - start.y;
            let len = (dx * dx + dy * dy).sqrt().max(1.0);
            let ux = dx / len;
            let uy = dy / len;
            let head = 5.5;
            let p1 = D2D_POINT_2F {
                x: end.x - ux * head - uy * 3.5,
                y: end.y - uy * head + ux * 3.5,
            };
            let p2 = D2D_POINT_2F {
                x: end.x - ux * head + uy * 3.5,
                y: end.y - uy * head - ux * 3.5,
            };
            rt.DrawLine(end, p1, &accent_b, 1.8, Some(&res.round_stroke));
            rt.DrawLine(end, p2, &accent_b, 1.8, Some(&res.round_stroke));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_segment_button(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    r: D2D_RECT_F,
    label: &str,
    active: bool,
    hovered: bool,
) {
    draw_segment_button_ex(rt, res, brushes, palette, r, label, active, hovered, false);
}

#[allow(clippy::too_many_arguments)]
fn draw_segment_button_ex(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    r: D2D_RECT_F,
    label: &str,
    active: bool,
    hovered: bool,
    pressed: bool,
) {
    unsafe {
        let bg = if pressed {
            palette.button_active_bg
        } else if active {
            palette.accent_fill
        } else if hovered {
            palette.button_hover
        } else {
            palette.button_bg
        };
        let rr = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: 5.0,
            radiusY: 5.0,
        };
        if let Some(b) = brushes.get(rt, bg) {
            rt.FillRoundedRectangle(&rr, &b);
        }
        if pressed {
            if let Some(border) = brushes.get(rt, palette.button_active_fg) {
                rt.DrawRoundedRectangle(&rr, &border, 1.0, None);
            }
        } else if !active && let Some(border) = brushes.get(rt, palette.button_border) {
            rt.DrawRoundedRectangle(&rr, &border, 1.0, None);
        }
        let fg = if pressed {
            palette.button_active_fg
        } else if active {
            palette.on_accent_fg
        } else if hovered {
            palette.button_hover_fg
        } else {
            palette.text_primary
        };
        if let Some(t) = brushes.get(rt, fg) {
            draw_text(rt, res, label, &res.fmt_button, &r, &t);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_danger_button(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    r: D2D_RECT_F,
    label: &str,
    filled: bool,
    hovered: bool,
    pressed: bool,
) {
    unsafe {
        let rr = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: 5.0,
            radiusY: 5.0,
        };
        let bg = if pressed {
            palette.button_active_bg
        } else if filled {
            if hovered {
                with_alpha(palette.status_err, 0.90)
            } else {
                palette.status_err
            }
        } else if hovered {
            palette.danger_hover_bg
        } else {
            palette.button_bg
        };
        if let Some(b) = brushes.get(rt, bg) {
            rt.FillRoundedRectangle(&rr, &b);
        }
        if pressed {
            if let Some(border) = brushes.get(rt, palette.button_active_fg) {
                rt.DrawRoundedRectangle(&rr, &border, 1.0, None);
            }
        } else if !filled {
            let border_col = palette.status_err_border;
            if let Some(border) = brushes.get(rt, border_col) {
                rt.DrawRoundedRectangle(&rr, &border, 1.0, None);
            }
        }
        let fg = if pressed {
            palette.button_active_fg
        } else if filled {
            best_on_accent_fg(palette.status_err)
        } else if hovered {
            palette.danger_hover_fg
        } else {
            palette.status_err
        };
        if let Some(t) = brushes.get(rt, fg) {
            draw_text(rt, res, label, &res.fmt_button, &r, &t);
        }
    }
}

fn draw_toggle_enabled(
    rt: &ID2D1RenderTarget,
    brushes: &mut BrushCache,
    palette: &Palette,
    r: D2D_RECT_F,
    on: bool,
    hovered: bool,
    enabled: bool,
) {
    if enabled {
        draw_toggle(rt, brushes, palette, r, on, hovered);
        return;
    }
    unsafe {
        let radius = (r.bottom - r.top) * 0.5;
        let rr = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: radius,
            radiusY: radius,
        };
        if on {
            if let Some(b) = brushes.get(rt, with_alpha(palette.accent_fill, 0.35)) {
                rt.FillRoundedRectangle(&rr, &b);
            }
            if let Some(kb) = brushes.get(rt, with_alpha(palette.on_accent_fg, 0.6)) {
                let knob = D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: r.right - radius,
                        y: r.top + radius,
                    },
                    radiusX: 5.8,
                    radiusY: 5.8,
                };
                rt.FillEllipse(&knob, &kb);
            }
        } else {
            if let Some(b) = brushes.get(rt, with_alpha(palette.toggle_off_bg, 0.5)) {
                rt.FillRoundedRectangle(&rr, &b);
            }
            if let Some(border) = brushes.get(rt, with_alpha(palette.toggle_off_border, 0.45)) {
                rt.DrawRoundedRectangle(&rr, &border, 1.0, None);
            }
            if let Some(kb) = brushes.get(rt, with_alpha(palette.text_muted, 0.55)) {
                let knob = D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: r.left + radius,
                        y: r.top + radius,
                    },
                    radiusX: 5.8,
                    radiusY: 5.8,
                };
                rt.FillEllipse(&knob, &kb);
            }
        }
    }
}

fn draw_toggle(
    rt: &ID2D1RenderTarget,
    brushes: &mut BrushCache,
    palette: &Palette,
    r: D2D_RECT_F,
    on: bool,
    hovered: bool,
) {
    unsafe {
        let radius = (r.bottom - r.top) * 0.5;
        let rr = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: radius,
            radiusY: radius,
        };
        if on {
            let col = if hovered {
                palette.accent_hover
            } else {
                palette.accent_fill
            };
            if let Some(b) = brushes.get(rt, col) {
                rt.FillRoundedRectangle(&rr, &b);
            }
            let knob_col = palette.on_accent_fg;
            if let Some(kb) = brushes.get(rt, knob_col) {
                let knob = D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: r.right - radius,
                        y: r.top + radius,
                    },
                    radiusX: if hovered { 6.8 } else { 5.8 },
                    radiusY: if hovered { 6.8 } else { 5.8 },
                };
                rt.FillEllipse(&knob, &kb);
            }
        } else {
            if let Some(b) = brushes.get(rt, palette.toggle_off_bg) {
                rt.FillRoundedRectangle(&rr, &b);
            }
            if let Some(border) = brushes.get(rt, palette.toggle_off_border) {
                rt.DrawRoundedRectangle(&rr, &border, 1.0, None);
            }
            if let Some(kb) = brushes.get(rt, palette.text_secondary) {
                let knob = D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: r.left + radius,
                        y: r.top + radius,
                    },
                    radiusX: if hovered { 6.8 } else { 5.8 },
                    radiusY: if hovered { 6.8 } else { 5.8 },
                };
                rt.FillEllipse(&knob, &kb);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IconKind {
    Monitor,
    Laptop,
    Link,
    LinkOff,
    Refresh,
    Settings,
    Contrast,
    Volume,
    VolumeMuted,
    Power,
    PowerOff,
    Sun,
    InputSource,
    ChevronDown,
    ChevronUp,
    Sliders,
    Clock,
    Keyboard,
    Sensor,
    Info,
}

fn link_icon_kind(linked: bool) -> IconKind {
    if linked {
        IconKind::Link
    } else {
        IconKind::LinkOff
    }
}

fn power_icon_kind(power_on: bool) -> IconKind {
    if power_on {
        IconKind::Power
    } else {
        IconKind::PowerOff
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_icon_button(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    brushes: &mut BrushCache,
    palette: &Palette,
    r: D2D_RECT_F,
    hovered: bool,
    active: bool,
    icon: IconKind,
) {
    unsafe {
        if active {
            if let Some(ab) = brushes.get(rt, palette.button_active_bg) {
                let rr = D2D1_ROUNDED_RECT {
                    rect: r,
                    radiusX: 5.0,
                    radiusY: 5.0,
                };
                rt.FillRoundedRectangle(&rr, &ab);
            }
            if let Some(border_b) = brushes.get(rt, palette.button_active_fg) {
                let rr = D2D1_ROUNDED_RECT {
                    rect: rect(r.left + 0.5, r.top + 0.5, r.right - 0.5, r.bottom - 0.5),
                    radiusX: 5.0,
                    radiusY: 5.0,
                };
                rt.DrawRoundedRectangle(&rr, &border_b, 1.0, None);
            }
        } else if hovered && let Some(hb) = brushes.get(rt, palette.button_hover) {
            let rr = D2D1_ROUNDED_RECT {
                rect: r,
                radiusX: 5.0,
                radiusY: 5.0,
            };
            rt.FillRoundedRectangle(&rr, &hb);
        }
        let col = if active {
            palette.button_active_fg
        } else if hovered {
            palette.button_hover_fg
        } else {
            palette.text_secondary
        };
        if let Some(brush) = brushes.get(rt, col) {
            let cx = (r.left + r.right) * 0.5;
            let cy = (r.top + r.bottom) * 0.5;
            draw_vector_icon(rt, res, D2D_POINT_2F { x: cx, y: cy }, 7.6, icon, &brush);
        }
    }
}

fn draw_vector_icon(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    center: D2D_POINT_2F,
    radius: f32,
    icon: IconKind,
    brush: &ID2D1SolidColorBrush,
) {
    unsafe {
        let cx = center.x;
        let cy = center.y;
        let sw = 1.35f32;
        match icon {
            IconKind::Monitor => {
                let screen = D2D1_ROUNDED_RECT {
                    rect: rect(
                        cx - radius,
                        cy - radius * 0.72,
                        cx + radius,
                        cy + radius * 0.42,
                    ),
                    radiusX: 1.5,
                    radiusY: 1.5,
                };
                rt.DrawRoundedRectangle(&screen, brush, sw, Some(&res.round_stroke));
                rt.DrawLine(
                    D2D_POINT_2F {
                        x: cx,
                        y: cy + radius * 0.42,
                    },
                    D2D_POINT_2F {
                        x: cx,
                        y: cy + radius * 0.78,
                    },
                    brush,
                    sw,
                    Some(&res.round_stroke),
                );
                rt.DrawLine(
                    D2D_POINT_2F {
                        x: cx - radius * 0.45,
                        y: cy + radius * 0.78,
                    },
                    D2D_POINT_2F {
                        x: cx + radius * 0.45,
                        y: cy + radius * 0.78,
                    },
                    brush,
                    sw,
                    Some(&res.round_stroke),
                );
            }
            IconKind::Laptop => {
                let screen = D2D1_ROUNDED_RECT {
                    rect: rect(
                        cx - radius * 0.85,
                        cy - radius * 0.68,
                        cx + radius * 0.85,
                        cy + radius * 0.36,
                    ),
                    radiusX: 1.2,
                    radiusY: 1.2,
                };
                rt.DrawRoundedRectangle(&screen, brush, sw, Some(&res.round_stroke));
                rt.DrawLine(
                    D2D_POINT_2F {
                        x: cx - radius * 1.05,
                        y: cy + radius * 0.62,
                    },
                    D2D_POINT_2F {
                        x: cx + radius * 1.05,
                        y: cy + radius * 0.62,
                    },
                    brush,
                    sw * 1.15,
                    Some(&res.round_stroke),
                );
            }
            IconKind::Link => {
                let left = D2D1_ROUNDED_RECT {
                    rect: rect(
                        cx - radius * 0.92,
                        cy - radius * 0.35,
                        cx + radius * 0.12,
                        cy + radius * 0.45,
                    ),
                    radiusX: radius * 0.4,
                    radiusY: radius * 0.4,
                };
                let right = D2D1_ROUNDED_RECT {
                    rect: rect(
                        cx - radius * 0.12,
                        cy - radius * 0.45,
                        cx + radius * 0.92,
                        cy + radius * 0.35,
                    ),
                    radiusX: radius * 0.4,
                    radiusY: radius * 0.4,
                };
                rt.DrawRoundedRectangle(&left, brush, sw, Some(&res.round_stroke));
                rt.DrawRoundedRectangle(&right, brush, sw, Some(&res.round_stroke));
            }
            IconKind::LinkOff => {
                // Separated chain links with a clear diagonal slash
                let left = D2D1_ROUNDED_RECT {
                    rect: rect(
                        cx - radius * 0.96,
                        cy - radius * 0.35,
                        cx - radius * 0.10,
                        cy + radius * 0.45,
                    ),
                    radiusX: radius * 0.38,
                    radiusY: radius * 0.38,
                };
                let right = D2D1_ROUNDED_RECT {
                    rect: rect(
                        cx + radius * 0.10,
                        cy - radius * 0.45,
                        cx + radius * 0.96,
                        cy + radius * 0.35,
                    ),
                    radiusX: radius * 0.38,
                    radiusY: radius * 0.38,
                };
                rt.DrawRoundedRectangle(&left, brush, sw, Some(&res.round_stroke));
                rt.DrawRoundedRectangle(&right, brush, sw, Some(&res.round_stroke));
                rt.DrawLine(
                    D2D_POINT_2F {
                        x: cx - radius * 0.85,
                        y: cy - radius * 0.85,
                    },
                    D2D_POINT_2F {
                        x: cx + radius * 0.85,
                        y: cy + radius * 0.85,
                    },
                    brush,
                    sw * 1.1,
                    Some(&res.round_stroke),
                );
            }
            IconKind::Refresh => {
                let r = radius * 0.78;
                let mut prev = Matrix3x2::default();
                rt.GetTransform(&mut prev);
                let local = Matrix3x2 {
                    M11: r,
                    M12: 0.0,
                    M21: 0.0,
                    M22: r,
                    M31: cx,
                    M32: cy,
                };
                rt.SetTransform(&(local * prev));
                rt.DrawGeometry(
                    &res.icon_refresh_arc,
                    brush,
                    sw / r.max(0.001),
                    Some(&res.round_stroke),
                );
                rt.SetTransform(&prev);
                let end_ang = (25.0f32 + 290.0f32).to_radians();
                let ex = cx + r * end_ang.cos();
                let ey = cy + r * end_ang.sin();
                rt.DrawLine(
                    D2D_POINT_2F {
                        x: ex,
                        y: ey - radius * 0.36,
                    },
                    D2D_POINT_2F { x: ex, y: ey },
                    brush,
                    sw,
                    Some(&res.round_stroke),
                );
                rt.DrawLine(
                    D2D_POINT_2F {
                        x: ex - radius * 0.36,
                        y: ey,
                    },
                    D2D_POINT_2F { x: ex, y: ey },
                    brush,
                    sw,
                    Some(&res.round_stroke),
                );
            }
            IconKind::Settings => {
                let outer_r = radius * 0.62;
                let inner_r = radius * 0.30;
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: center,
                        radiusX: outer_r,
                        radiusY: outer_r,
                    },
                    brush,
                    sw,
                    Some(&res.round_stroke),
                );
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: center,
                        radiusX: inner_r,
                        radiusY: inner_r,
                    },
                    brush,
                    sw * 0.9,
                    Some(&res.round_stroke),
                );
                for i in 0..8 {
                    let ang = (i as f32) * std::f32::consts::FRAC_PI_4;
                    let c = ang.cos();
                    let s = ang.sin();
                    rt.DrawLine(
                        D2D_POINT_2F {
                            x: cx + c * (outer_r + 0.2),
                            y: cy + s * (outer_r + 0.2),
                        },
                        D2D_POINT_2F {
                            x: cx + c * (radius * 0.92),
                            y: cy + s * (radius * 0.92),
                        },
                        brush,
                        sw * 1.15,
                        Some(&res.round_stroke),
                    );
                }
            }
            IconKind::Contrast => {
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: center,
                        radiusX: radius,
                        radiusY: radius,
                    },
                    brush,
                    sw,
                    None,
                );
                let mut prev = Matrix3x2::default();
                rt.GetTransform(&mut prev);
                let local = Matrix3x2 {
                    M11: radius,
                    M12: 0.0,
                    M21: 0.0,
                    M22: radius,
                    M31: cx,
                    M32: cy,
                };
                rt.SetTransform(&(local * prev));
                rt.FillGeometry(&res.icon_contrast_half, brush, None);
                rt.SetTransform(&prev);
            }
            IconKind::Volume | IconKind::VolumeMuted => {
                let mut prev = Matrix3x2::default();
                rt.GetTransform(&mut prev);
                let local = Matrix3x2 {
                    M11: radius,
                    M12: 0.0,
                    M21: 0.0,
                    M22: radius,
                    M31: cx,
                    M32: cy,
                };
                rt.SetTransform(&(local * prev));
                rt.DrawGeometry(
                    &res.icon_volume_body,
                    brush,
                    (sw * 0.9) / radius.max(0.001),
                    Some(&res.round_stroke),
                );
                rt.SetTransform(&prev);
                if matches!(icon, IconKind::Volume) {
                    rt.DrawLine(
                        D2D_POINT_2F {
                            x: cx + radius * 0.36,
                            y: cy - radius * 0.28,
                        },
                        D2D_POINT_2F {
                            x: cx + radius * 0.44,
                            y: cy,
                        },
                        brush,
                        sw * 0.9,
                        Some(&res.round_stroke),
                    );
                    rt.DrawLine(
                        D2D_POINT_2F {
                            x: cx + radius * 0.44,
                            y: cy,
                        },
                        D2D_POINT_2F {
                            x: cx + radius * 0.36,
                            y: cy + radius * 0.28,
                        },
                        brush,
                        sw * 0.9,
                        Some(&res.round_stroke),
                    );
                    rt.DrawLine(
                        D2D_POINT_2F {
                            x: cx + radius * 0.68,
                            y: cy - radius * 0.54,
                        },
                        D2D_POINT_2F {
                            x: cx + radius * 0.84,
                            y: cy,
                        },
                        brush,
                        sw * 0.9,
                        Some(&res.round_stroke),
                    );
                    rt.DrawLine(
                        D2D_POINT_2F {
                            x: cx + radius * 0.84,
                            y: cy,
                        },
                        D2D_POINT_2F {
                            x: cx + radius * 0.68,
                            y: cy + radius * 0.54,
                        },
                        brush,
                        sw * 0.9,
                        Some(&res.round_stroke),
                    );
                } else {
                    rt.DrawLine(
                        D2D_POINT_2F {
                            x: cx + radius * 0.35,
                            y: cy - radius * 0.36,
                        },
                        D2D_POINT_2F {
                            x: cx + radius * 0.9,
                            y: cy + radius * 0.36,
                        },
                        brush,
                        sw,
                        Some(&res.round_stroke),
                    );
                    rt.DrawLine(
                        D2D_POINT_2F {
                            x: cx + radius * 0.9,
                            y: cy - radius * 0.36,
                        },
                        D2D_POINT_2F {
                            x: cx + radius * 0.35,
                            y: cy + radius * 0.36,
                        },
                        brush,
                        sw,
                        Some(&res.round_stroke),
                    );
                }
            }
            IconKind::Power | IconKind::PowerOff => {
                // U+E7E8 equivalent: open ring at top + vertical stem (+ diagonal slash for PowerOff)
                let r = radius * 0.78;
                let mut prev = Matrix3x2::default();
                rt.GetTransform(&mut prev);
                let local = Matrix3x2 {
                    M11: r,
                    M12: 0.0,
                    M21: 0.0,
                    M22: r,
                    M31: cx,
                    M32: cy,
                };
                rt.SetTransform(&(local * prev));
                rt.DrawGeometry(
                    &res.icon_power_arc,
                    brush,
                    sw / r.max(0.001),
                    Some(&res.round_stroke),
                );
                rt.SetTransform(&prev);
                rt.DrawLine(
                    D2D_POINT_2F {
                        x: cx,
                        y: cy - radius * 0.95,
                    },
                    D2D_POINT_2F {
                        x: cx,
                        y: cy - radius * 0.1,
                    },
                    brush,
                    sw,
                    Some(&res.round_stroke),
                );
                if matches!(icon, IconKind::PowerOff) {
                    rt.DrawLine(
                        D2D_POINT_2F {
                            x: cx - radius * 0.85,
                            y: cy - radius * 0.85,
                        },
                        D2D_POINT_2F {
                            x: cx + radius * 0.85,
                            y: cy + radius * 0.85,
                        },
                        brush,
                        sw * 1.1,
                        Some(&res.round_stroke),
                    );
                }
            }
            IconKind::Sun => {
                let core = radius * 0.44;
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: center,
                        radiusX: core,
                        radiusY: core,
                    },
                    brush,
                    sw * 0.95,
                    None,
                );
                for i in 0..8 {
                    let ang = (i as f32) * std::f32::consts::FRAC_PI_4;
                    let c = ang.cos();
                    let s = ang.sin();
                    rt.DrawLine(
                        D2D_POINT_2F {
                            x: cx + c * (core + 1.8),
                            y: cy + s * (core + 1.8),
                        },
                        D2D_POINT_2F {
                            x: cx + c * radius,
                            y: cy + s * radius,
                        },
                        brush,
                        sw * 0.95,
                        Some(&res.round_stroke),
                    );
                }
            }
            IconKind::InputSource => {
                let box_r = D2D1_ROUNDED_RECT {
                    rect: rect(
                        cx - radius * 0.9,
                        cy - radius * 0.55,
                        cx + radius * 0.9,
                        cy + radius * 0.55,
                    ),
                    radiusX: 1.5,
                    radiusY: 1.5,
                };
                rt.DrawRoundedRectangle(&box_r, brush, sw * 0.9, Some(&res.round_stroke));
                rt.DrawLine(
                    D2D_POINT_2F {
                        x: cx - radius * 0.45,
                        y: cy,
                    },
                    D2D_POINT_2F {
                        x: cx + radius * 0.35,
                        y: cy,
                    },
                    brush,
                    sw * 0.9,
                    Some(&res.round_stroke),
                );
                rt.DrawLine(
                    D2D_POINT_2F {
                        x: cx + radius * 0.1,
                        y: cy - radius * 0.28,
                    },
                    D2D_POINT_2F {
                        x: cx + radius * 0.4,
                        y: cy,
                    },
                    brush,
                    sw * 0.9,
                    Some(&res.round_stroke),
                );
                rt.DrawLine(
                    D2D_POINT_2F {
                        x: cx + radius * 0.1,
                        y: cy + radius * 0.28,
                    },
                    D2D_POINT_2F {
                        x: cx + radius * 0.4,
                        y: cy,
                    },
                    brush,
                    sw * 0.9,
                    Some(&res.round_stroke),
                );
            }
            IconKind::ChevronDown => {
                rt.DrawLine(
                    D2D_POINT_2F {
                        x: cx - radius * 0.8,
                        y: cy - radius * 0.35,
                    },
                    D2D_POINT_2F {
                        x: cx,
                        y: cy + radius * 0.4,
                    },
                    brush,
                    sw,
                    Some(&res.round_stroke),
                );
                rt.DrawLine(
                    D2D_POINT_2F {
                        x: cx,
                        y: cy + radius * 0.4,
                    },
                    D2D_POINT_2F {
                        x: cx + radius * 0.8,
                        y: cy - radius * 0.35,
                    },
                    brush,
                    sw,
                    Some(&res.round_stroke),
                );
            }
            IconKind::ChevronUp => {
                rt.DrawLine(
                    D2D_POINT_2F {
                        x: cx - radius * 0.8,
                        y: cy + radius * 0.35,
                    },
                    D2D_POINT_2F {
                        x: cx,
                        y: cy - radius * 0.4,
                    },
                    brush,
                    sw,
                    Some(&res.round_stroke),
                );
                rt.DrawLine(
                    D2D_POINT_2F {
                        x: cx,
                        y: cy - radius * 0.4,
                    },
                    D2D_POINT_2F {
                        x: cx + radius * 0.8,
                        y: cy + radius * 0.35,
                    },
                    brush,
                    sw,
                    Some(&res.round_stroke),
                );
            }
            IconKind::Sliders => {
                for (i, kx) in [-0.35f32, 0.35, -0.1].iter().enumerate() {
                    let ly = cy + (i as f32 - 1.0) * radius * 0.62;
                    rt.DrawLine(
                        D2D_POINT_2F {
                            x: cx - radius * 0.85,
                            y: ly,
                        },
                        D2D_POINT_2F {
                            x: cx + radius * 0.85,
                            y: ly,
                        },
                        brush,
                        sw * 0.9,
                        Some(&res.round_stroke),
                    );
                    rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F {
                                x: cx + kx * radius,
                                y: ly,
                            },
                            radiusX: 2.0,
                            radiusY: 2.0,
                        },
                        brush,
                    );
                }
            }
            IconKind::Clock => {
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: center,
                        radiusX: radius * 0.85,
                        radiusY: radius * 0.85,
                    },
                    brush,
                    sw * 0.95,
                    None,
                );
                rt.DrawLine(
                    center,
                    D2D_POINT_2F {
                        x: cx,
                        y: cy - radius * 0.5,
                    },
                    brush,
                    sw * 0.95,
                    Some(&res.round_stroke),
                );
                rt.DrawLine(
                    center,
                    D2D_POINT_2F {
                        x: cx + radius * 0.4,
                        y: cy + radius * 0.1,
                    },
                    brush,
                    sw * 0.95,
                    Some(&res.round_stroke),
                );
            }
            IconKind::Keyboard => {
                let kb = D2D1_ROUNDED_RECT {
                    rect: rect(
                        cx - radius * 0.95,
                        cy - radius * 0.55,
                        cx + radius * 0.95,
                        cy + radius * 0.55,
                    ),
                    radiusX: 1.5,
                    radiusY: 1.5,
                };
                rt.DrawRoundedRectangle(&kb, brush, sw * 0.9, Some(&res.round_stroke));
                rt.DrawLine(
                    D2D_POINT_2F {
                        x: cx - radius * 0.45,
                        y: cy + radius * 0.22,
                    },
                    D2D_POINT_2F {
                        x: cx + radius * 0.45,
                        y: cy + radius * 0.22,
                    },
                    brush,
                    sw * 0.9,
                    Some(&res.round_stroke),
                );
            }
            IconKind::Sensor => {
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: center,
                        radiusX: radius * 0.3,
                        radiusY: radius * 0.3,
                    },
                    brush,
                );
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: center,
                        radiusX: radius * 0.65,
                        radiusY: radius * 0.65,
                    },
                    brush,
                    sw * 0.85,
                    None,
                );
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: center,
                        radiusX: radius * 0.98,
                        radiusY: radius * 0.98,
                    },
                    brush,
                    sw * 0.7,
                    None,
                );
            }
            IconKind::Info => {
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: center,
                        radiusX: radius * 0.88,
                        radiusY: radius * 0.88,
                    },
                    brush,
                    sw * 0.95,
                    None,
                );
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F {
                            x: cx,
                            y: cy - radius * 0.4,
                        },
                        radiusX: 1.0,
                        radiusY: 1.0,
                    },
                    brush,
                );
                rt.DrawLine(
                    D2D_POINT_2F {
                        x: cx,
                        y: cy - radius * 0.08,
                    },
                    D2D_POINT_2F {
                        x: cx,
                        y: cy + radius * 0.45,
                    },
                    brush,
                    sw,
                    Some(&res.round_stroke),
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn make_text_format(
    factory: &IDWriteFactory,
    font_family: PCWSTR,
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
    size: f32,
    align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
    locale: PCWSTR,
    is_rtl: bool,
    wrapping: DWRITE_WORD_WRAPPING,
) -> windows::core::Result<IDWriteTextFormat> {
    unsafe {
        let fmt = factory.CreateTextFormat(
            font_family,
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            locale,
        )?;
        fmt.SetTextAlignment(align)?;
        fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        fmt.SetWordWrapping(wrapping)?;
        if is_rtl {
            fmt.SetReadingDirection(DWRITE_READING_DIRECTION_RIGHT_TO_LEFT)?;
        }
        Ok(fmt)
    }
}

fn draw_text(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    text: &str,
    fmt: &IDWriteTextFormat,
    layout_rect: &D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
) {
    let mut utf16 = res.utf16_buf.borrow_mut();
    utf16.clear();
    utf16.extend(text.encode_utf16());
    unsafe {
        rt.DrawText(
            &utf16,
            fmt,
            layout_rect,
            brush,
            windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_CLIP,
            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

#[inline]
pub const fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

#[inline]
fn hit_rect(r: D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_dimensions_match_win11_and_classic_specs() {
        for count in [1usize, 2, 3, 6] {
            let (w11, h11) = overlay_dimensions(count, false, 1.0);
            assert_eq!(w11, OVERLAY_WIDTH_DIP);
            assert_eq!(h11, 24.0 + count as f32 * 28.0);

            let (wc, hc) = overlay_dimensions(count, true, 1.0);
            assert_eq!(wc, (26.0 + 40.0 * count as f32).max(110.0));
            assert_eq!(hc, 138.0);
        }
        assert_eq!(overlay_dimensions(1, true, 1.0), (110.0, 138.0));
        assert_eq!(overlay_dimensions(2, true, 1.0), (110.0, 138.0));
        assert_eq!(overlay_dimensions(3, true, 1.0), (146.0, 138.0));
        assert_eq!(overlay_dimensions(6, true, 1.0), (266.0, 138.0));
    }

    #[test]
    fn overlay_dimensions_and_classic_columns_scale_with_text_scale() {
        // Clamping below 1.0 and above 2.25.
        assert_eq!(
            overlay_dimensions(2, false, 0.5),
            overlay_dimensions(2, false, 1.0)
        );
        assert_eq!(
            overlay_dimensions(2, false, 3.0),
            overlay_dimensions(2, false, 2.25)
        );

        let scales = [1.0f32, 1.25, 1.5, 2.0, 2.25];
        for count in [1usize, 2, 4] {
            let mut prev_w11 = 0.0f32;
            let mut prev_h11 = 0.0f32;
            let mut prev_wc = 0.0f32;
            let mut prev_hc = 0.0f32;

            for &ts in &scales {
                let (w11, h11) = overlay_dimensions(count, false, ts);
                assert!(w11 >= prev_w11);
                assert!(h11 >= prev_h11);
                prev_w11 = w11;
                prev_h11 = h11;

                let (wc, hc) = overlay_dimensions(count, true, ts);
                assert!(wc >= prev_wc);
                assert!(hc >= prev_hc);
                prev_wc = wc;
                prev_hc = hc;

                let cols = compute_classic_overlay_columns(count, wc, hc, ts, false);
                assert_eq!(cols.len(), count);
                for (i, col) in cols.iter().enumerate() {
                    assert!(col.value_rect.left >= 0.0 && col.value_rect.right <= wc);
                    assert!(col.value_rect.top > col.track_rect.bottom);
                    assert!(col.value_rect.bottom <= hc);
                    assert!(
                        col.value_rect.bottom - col.value_rect.top >= (20.0 * ts).floor(),
                        "value box height should grow for ts={ts}"
                    );
                    if i > 0 {
                        assert!(col.value_rect.left >= cols[i - 1].value_rect.right - 1e-4);
                    }
                }
            }
            assert!(prev_w11 > OVERLAY_WIDTH_DIP);
            assert!(prev_hc > 138.0);
        }
    }

    #[test]
    fn classic_overlay_column_geometry_bounds_centering_and_clamping() {
        for count in [1usize, 2, 3, 6] {
            let (w, h) = overlay_dimensions(count, true, 1.0);
            let cols = compute_classic_overlay_columns(count, w, h, 1.0, false);
            assert_eq!(cols.len(), count);

            // Group is horizontally centered within [0, w].
            let left_margin = cols.first().unwrap().value_rect.left;
            let right_margin = w - cols.last().unwrap().value_rect.right;
            assert!(
                (left_margin - right_margin).abs() < 1e-4,
                "count={count}: left_margin={left_margin}, right_margin={right_margin}"
            );
            assert!(left_margin >= 0.0);

            for (i, col) in cols.iter().enumerate() {
                assert!(col.icon_center.x > 0.0 && col.icon_center.x < w);
                assert!(col.icon_center.y > 0.0 && col.icon_center.y < col.track_rect.top);
                assert!(col.track_rect.left >= 0.0 && col.track_rect.right <= w);
                assert!(col.track_rect.bottom > col.track_rect.top);
                assert!(col.value_rect.left >= 0.0 && col.value_rect.right <= w);
                assert!(col.value_rect.top > col.track_rect.bottom);
                assert!(col.value_rect.bottom <= h);

                if i > 0 {
                    assert!(
                        col.value_rect.left >= cols[i - 1].value_rect.right - 1e-4,
                        "columns overlap at count={count}, idx={i}"
                    );
                }

                // 0% and 100% (and >100% clamped) bottom-to-top fill rects.
                let f0 = col.fill_rect(0);
                assert_eq!(f0.top, col.track_rect.bottom);
                assert_eq!(f0.bottom, col.track_rect.bottom);

                let f100 = col.fill_rect(100);
                assert_eq!(f100.top, col.track_rect.top);
                assert_eq!(f100.bottom, col.track_rect.bottom);

                let f200 = col.fill_rect(200);
                assert_eq!(f200.top, col.track_rect.top);
                assert_eq!(f200.bottom, col.track_rect.bottom);
            }
        }
    }

    #[test]
    fn panel_layout_hit_test_returns_stable_monitor_ids() {
        let monitors = MonitorInfo::mock_monitors();
        let settings = AppSettings::default();
        let expanded = HashSet::new();
        // Simulate hiding monitor 0 so only monitor 1 is visible.
        let vis = &monitors[1..];
        let layout = PanelLayout::compute_with_settings(PANEL_WIDTH_DIP, vis, &expanded, &settings);
        assert_eq!(layout.rows.len(), 1);
        assert_eq!(layout.rows[0].monitor_id, monitors[1].id);
        assert!(layout.row_by_id(&monitors[1].id).is_some());
        assert!(layout.row_by_id(&monitors[0].id).is_none());

        let sr = layout.rows[0].brightness_slider;
        let hit = layout.hit_test((sr.hit.left + sr.hit.right) * 0.5, sr.center_y);
        assert_eq!(hit, PanelHit::BrightnessSlider(monitors[1].id.clone()));
    }

    #[test]
    fn panel_layout_cache_reuses_and_invalidates_on_state_changes() {
        let mut monitors = MonitorInfo::mock_monitors();
        monitors[0].gamma_brightness = Some(60);
        let mut settings = AppSettings::default();
        let mut expanded = HashSet::new();
        let mut cache = PanelLayoutCache::new();
        assert!(
            cache.cached().is_none(),
            "unpopulated cache must return None"
        );

        {
            let (indices, layout) = cache.get_or_compute(
                PANEL_WIDTH_DIP,
                &monitors,
                &expanded,
                &settings,
                false,
                None,
            );
            assert_eq!(layout.rows.len(), monitors.len());
            assert_eq!(indices.len(), monitors.len());
        }
        assert_eq!(cache.recompute_count, 1);
        let (cached_indices, cached_layout) = cache
            .cached()
            .expect("populated cache must return Some from cached()");
        assert_eq!(cached_indices.len(), monitors.len());
        assert_eq!(cached_layout.rows.len(), monitors.len());

        // Repeated query with identical inputs must hit the cache without recomputing.
        let _ = cache.get_or_compute(
            PANEL_WIDTH_DIP,
            &monitors,
            &expanded,
            &settings,
            false,
            None,
        );
        assert_eq!(cache.recompute_count, 1);

        // Live slider value changes (brightness, contrast, volume, muted, gamma) must keep hitting the cache.
        monitors[0].brightness = (monitors[0].brightness + 15) % 100;
        monitors[0].contrast = 42;
        monitors[0].volume = 77;
        monitors[0].muted = true;
        monitors[0].gamma_brightness = Some(75);
        let _ = cache.get_or_compute(
            PANEL_WIDTH_DIP,
            &monitors,
            &expanded,
            &settings,
            false,
            None,
        );
        assert_eq!(
            cache.recompute_count, 1,
            "live slider drags must not invalidate PanelLayoutCache"
        );

        // Expanding features invalidates and recomputes.
        expanded.insert(monitors[0].id.clone());
        let _ = cache.get_or_compute(
            PANEL_WIDTH_DIP,
            &monitors,
            &expanded,
            &settings,
            false,
            None,
        );
        assert_eq!(cache.recompute_count, 2);

        // Swapping expanded monitor ID (same expanded.len()) must invalidate and recompute.
        expanded.clear();
        expanded.insert(monitors[1].id.clone());
        let _ = cache.get_or_compute(
            PANEL_WIDTH_DIP,
            &monitors,
            &expanded,
            &settings,
            false,
            None,
        );
        assert_eq!(cache.recompute_count, 3);

        // Input discovery (new or renamed input labels) must invalidate and recompute.
        monitors[1].supports_input = true;
        monitors[1]
            .inputs
            .push(tt_core::InputSource::new(0x1B, "USB-C Dock Ultra"));
        let _ = cache.get_or_compute(
            PANEL_WIDTH_DIP,
            &monitors,
            &expanded,
            &settings,
            false,
            None,
        );
        assert_eq!(cache.recompute_count, 4);

        // Swapping monitor order (same monitors.len()) must invalidate and recompute.
        monitors.swap(0, 1);
        let _ = cache.get_or_compute(
            PANEL_WIDTH_DIP,
            &monitors,
            &expanded,
            &settings,
            false,
            None,
        );
        assert_eq!(cache.recompute_count, 5);

        // Toggling gamma badge mode on an eligible DDC/CI monitor must change badge text and invalidate.
        let gamma_idx = monitors
            .iter()
            .position(|m| !m.is_internal && !m.is_hdr && m.gamma_brightness.is_some())
            .expect("expected eligible non-internal non-HDR monitor with gamma_brightness");
        assert_eq!(
            monitor_badge_text(&monitors[gamma_idx], &settings),
            "DDC/CI"
        );
        settings
            .gamma_as_main_slider
            .push(monitors[gamma_idx].key.clone());
        assert_eq!(monitor_badge_text(&monitors[gamma_idx], &settings), "GAMMA");
        let _ = cache.get_or_compute(
            PANEL_WIDTH_DIP,
            &monitors,
            &expanded,
            &settings,
            false,
            None,
        );
        assert_eq!(cache.recompute_count, 6);

        // Toggling HDR/SDR slider mode must invalidate and recompute, while live SDR nits drags stay cached.
        monitors[gamma_idx].is_hdr = true;
        monitors[gamma_idx].sdr_white_level_nits = Some(240.0);
        assert_eq!(monitor_badge_text(&monitors[gamma_idx], &settings), "HDR");
        let _ = cache.get_or_compute(
            PANEL_WIDTH_DIP,
            &monitors,
            &expanded,
            &settings,
            false,
            None,
        );
        assert_eq!(cache.recompute_count, 7);

        settings
            .sdr_as_main_slider
            .push(monitors[gamma_idx].key.clone());
        let _ = cache.get_or_compute(
            PANEL_WIDTH_DIP,
            &monitors,
            &expanded,
            &settings,
            false,
            None,
        );
        assert_eq!(cache.recompute_count, 8);

        monitors[gamma_idx].sdr_white_level_nits = Some(300.0);
        let _ = cache.get_or_compute(
            PANEL_WIDTH_DIP,
            &monitors,
            &expanded,
            &settings,
            false,
            None,
        );
        assert_eq!(
            cache.recompute_count, 8,
            "live SDR nits drags must not invalidate PanelLayoutCache"
        );

        // Toggling compact panel invalidates and recomputes.
        settings.compact_panel = true;
        let _ = cache.get_or_compute(
            PANEL_WIDTH_DIP,
            &monitors,
            &expanded,
            &settings,
            false,
            None,
        );
        assert_eq!(cache.recompute_count, 9);

        // Showing a panel banner invalidates and recomputes.
        let banner = PanelBanner {
            severity: BannerSeverity::Warning,
            message: "Test banner".to_string(),
            show_retry: false,
            quarantined_monitor_ids: Vec::new(),
        };
        let _ = cache.get_or_compute(
            PANEL_WIDTH_DIP,
            &monitors,
            &expanded,
            &settings,
            false,
            Some(&banner),
        );
        assert_eq!(cache.recompute_count, 10);

        // Explicit invalidate forces recompute even with identical inputs.
        cache.invalidate();
        assert!(
            cache.cached().is_none(),
            "invalidated panel cache must return None from cached()"
        );
        let _ = cache.get_or_compute(
            PANEL_WIDTH_DIP,
            &monitors,
            &expanded,
            &settings,
            false,
            Some(&banner),
        );
        assert_eq!(cache.recompute_count, 11);
    }

    #[test]
    fn settings_layout_cache_reuses_and_invalidates_on_key_changes() {
        let mut cache = SettingsLayoutCache::new();
        assert!(
            cache.cached().is_none(),
            "unpopulated settings cache must return None"
        );

        let _ = cache.get_or_compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::General,
            2,
            1,
            1,
            &[],
            0.0,
            false,
            false,
        );
        assert_eq!(cache.recompute_count, 1);
        assert_eq!(
            cache
                .cached()
                .expect("populated settings cache must return Some")
                .active_tab,
            SettingsTab::General
        );

        // Same key hits cache.
        let _ = cache.get_or_compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::General,
            2,
            1,
            1,
            &[],
            0.0,
            false,
            false,
        );
        assert_eq!(cache.recompute_count, 1);

        // Switching tab recomputes.
        let _ = cache.get_or_compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::About,
            2,
            1,
            1,
            &[],
            0.0,
            false,
            false,
        );
        assert_eq!(cache.recompute_count, 2);

        // Changing scroll recomputes.
        let _ = cache.get_or_compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::About,
            2,
            1,
            1,
            &[],
            24.0,
            false,
            false,
        );
        assert_eq!(cache.recompute_count, 3);

        // Changing monitor count recomputes.
        let _ = cache.get_or_compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::About,
            3,
            1,
            1,
            &[],
            24.0,
            false,
            false,
        );
        assert_eq!(cache.recompute_count, 4);

        cache.invalidate();
        assert!(
            cache.cached().is_none(),
            "invalidated settings cache must return None from cached()"
        );
    }

    #[test]
    fn segment_group_label_rect_handles_ltr_rtl_and_empty_slices() {
        let cl = 200.0;
        let cr = 600.0;
        let btns = [
            rect(380.0, 100.0, 450.0, 128.0),
            rect(456.0, 100.0, 526.0, 128.0),
            rect(532.0, 100.0, 600.0, 128.0),
        ];

        let ltr = segment_group_label_rect(cl, cr, &btns, false);
        assert_eq!(ltr.left, cl);
        assert_eq!(ltr.right, 370.0);
        assert_eq!(ltr.top, 100.0);
        assert_eq!(ltr.bottom, 128.0);

        let rtl_btns = [
            rect(200.0, 100.0, 268.0, 128.0),
            rect(274.0, 100.0, 344.0, 128.0),
            rect(350.0, 100.0, 420.0, 128.0),
        ];
        let rtl = segment_group_label_rect(cl, cr, &rtl_btns, true);
        assert_eq!(rtl.left, 430.0);
        assert_eq!(rtl.right, cr);
        assert_eq!(rtl.top, 100.0);
        assert_eq!(rtl.bottom, 128.0);

        let empty = segment_group_label_rect(cl, cr, &[], false);
        assert_eq!(empty.left, cl);
        assert_eq!(empty.right, cl);
    }

    #[test]
    fn settings_hotkeys_and_time_tabs_scroll_past_six_rows_with_pinned_footer() {
        let conflicts = vec![false, false, true, false, false, false, false, false];
        let hk_layout = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::Hotkeys,
            2,
            0,
            8,
            &conflicts,
            0.0,
            false,
            false,
        );
        assert_eq!(hk_layout.hotkey_rows.len(), 8);
        assert!(hk_layout.max_scroll > 0.0);
        assert!(hk_layout.hotkey_rows[2].has_conflict);
        assert!(
            hk_layout.hotkey_rows[2].row.bottom - hk_layout.hotkey_rows[2].row.top
                > hk_layout.hotkey_rows[0].row.bottom - hk_layout.hotkey_rows[0].row.top
        );

        // Badge hit-test works on visible row 0.
        let b = hk_layout.hotkey_rows[0].badge_rect;
        assert_eq!(
            hk_layout.hit_test((b.left + b.right) * 0.5, (b.top + b.bottom) * 0.5),
            SettingsHit::HotkeyBadge(0)
        );
        // Pinned footer controls remain reachable at max scroll.
        let scrolled = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::Hotkeys,
            2,
            0,
            8,
            &conflicts,
            hk_layout.max_scroll,
            false,
            false,
        );
        assert_eq!(scrolled.hotkey_add_btn.top, hk_layout.hotkey_add_btn.top);
        let add_r = scrolled.hotkey_add_btn;
        assert_eq!(
            scrolled.hit_test(
                (add_r.left + add_r.right) * 0.5,
                (add_r.top + add_r.bottom) * 0.5
            ),
            SettingsHit::HotkeyAdd
        );

        // Time Adjustments also removes the 6-row cap and scrolls.
        let time_layout = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::TimeAdjustments,
            2,
            8,
            0,
            &[],
            0.0,
            false,
            false,
        );
        assert_eq!(time_layout.time_rows.len(), 8);
        assert!(time_layout.max_scroll > 0.0);
    }

    #[test]
    fn settings_general_tab_hardware_rendering_toggle_hit_tests_without_overlap() {
        for has_warning in [false, true] {
            let initial = SettingsLayout::compute(
                SETTINGS_WIDTH_DIP,
                SETTINGS_HEIGHT_DIP,
                SettingsTab::General,
                2,
                0,
                0,
                &[],
                0.0,
                false,
                has_warning,
            );
            let scroll_y = (initial.toggle_hardware_rendering.bottom - initial.viewport.bottom
                + 16.0)
                .max(0.0);
            let layout = SettingsLayout::compute(
                SETTINGS_WIDTH_DIP,
                SETTINGS_HEIGHT_DIP,
                SettingsTab::General,
                2,
                0,
                0,
                &[],
                scroll_y,
                false,
                has_warning,
            );
            let r = layout.toggle_hardware_rendering;
            assert!(
                r.top >= layout.viewport.top && r.bottom <= layout.viewport.bottom,
                "hardware toggle should be inside scrollable viewport (has_warning={has_warning})"
            );
            let cx = (r.left + r.right) * 0.5;
            let cy = (r.top + r.bottom) * 0.5;
            assert_eq!(
                layout.hit_test(cx, cy),
                SettingsHit::ToggleHardwareRendering,
                "has_warning={has_warning}"
            );
            assert!(
                layout.toggle_hardware_rendering.top > layout.toggle_hide_lid.bottom,
                "hardware toggle overlaps hide_lid toggle (has_warning={has_warning})"
            );
            assert!(
                layout.toggle_mock.top > layout.toggle_hardware_rendering.bottom,
                "mock toggle overlaps hardware toggle (has_warning={has_warning})"
            );
            assert!(
                layout.scroll_minus.top > layout.toggle_mock.bottom,
                "scroll controls overlap mock toggle (has_warning={has_warning})"
            );
        }
    }

    #[test]
    fn brush_cache_starts_empty_and_clears() {
        let mut cache = BrushCache::new();
        assert!(cache.is_empty());
        assert_eq!(cache.len(), 0);
        cache.clear();
        assert!(cache.is_empty());
    }

    fn rects_overlap(a: D2D_RECT_F, b: D2D_RECT_F) -> bool {
        let eps = 0.01;
        a.left + eps < b.right
            && b.left + eps < a.right
            && a.top + eps < b.bottom
            && b.top + eps < a.bottom
    }

    #[test]
    fn settings_all_tabs_meet_minimum_target_size_and_do_not_overlap() {
        let settings = AppSettings {
            adjustment_times: vec![
                tt_core::AdjustmentTimeRule {
                    time: "08:00".to_string(),
                    brightness: 80,
                    enabled: true,
                    ..Default::default()
                },
                tt_core::AdjustmentTimeRule {
                    time: "sunset".to_string(),
                    brightness: 40,
                    enabled: true,
                    ..Default::default()
                },
            ],
            hotkeys: vec![
                tt_core::HotkeyBinding {
                    id: "hk1".to_string(),
                    name: "Up".to_string(),
                    accelerator: "Ctrl+Alt+Up".to_string(),
                    action: "brightness_up".to_string(),
                    enabled: true,
                    ..Default::default()
                },
                tt_core::HotkeyBinding {
                    id: "hk2".to_string(),
                    name: "Cycle".to_string(),
                    accelerator: "Ctrl+Alt+B".to_string(),
                    action: "cycle_brightness".to_string(),
                    enabled: true,
                    cycle_presets: vec![25, 50, 100],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let conflicts = [false, true];
        for &tab in &SettingsTab::ALL {
            for has_warning in [false, true] {
                for reset_confirm in [false, true] {
                    if tab != SettingsTab::General && (has_warning || reset_confirm) {
                        continue;
                    }
                    let layout = SettingsLayout::compute(
                        SETTINGS_WIDTH_DIP,
                        SETTINGS_HEIGHT_DIP,
                        tab,
                        2,
                        settings.adjustment_times.len(),
                        settings.hotkeys.len(),
                        &conflicts,
                        0.0,
                        reset_confirm,
                        has_warning,
                    );
                    let targets = layout.focus_order(&settings);
                    assert!(!targets.is_empty(), "tab={tab:?} should have focus targets");
                    for (hit, r) in &targets {
                        let w = r.right - r.left;
                        let h = r.bottom - r.top;
                        assert!(
                            w >= MIN_TARGET_SIZE_DIP - 0.01 && h >= MIN_TARGET_SIZE_DIP - 0.01,
                            "tab={tab:?} hit={hit:?} undersized: {w}x{h} DIP (has_warning={has_warning})"
                        );
                    }
                    let is_stepper_inline_edit_containment =
                        |parent: SettingsHit, child: SettingsHit| -> bool {
                            matches!(
                                (parent, child),
                                (
                                    SettingsHit::TimeRuleTimeMinus(a),
                                    SettingsHit::TimeRuleEditTime(b)
                                ) if a == b
                            ) || matches!(
                                (parent, child),
                                (SettingsHit::SunCalcLatMinus, SettingsHit::SunCalcEditCoords)
                            ) || matches!(
                                (parent, child),
                                (
                                    SettingsHit::HotkeyPresetMinus(a),
                                    SettingsHit::HotkeyEditVcp(b)
                                ) if a == b
                            )
                        };
                    for i in 0..targets.len() {
                        for j in (i + 1)..targets.len() {
                            let (hi, ri) = &targets[i];
                            let (hj, rj) = &targets[j];
                            // Only compare pairs that are both in the same layer (both pinned or both scrollable).
                            let si = is_scrollable_settings_hit(tab, *hi);
                            let sj = is_scrollable_settings_hit(tab, *hj);
                            if si == sj {
                                if is_stepper_inline_edit_containment(*hi, *hj) {
                                    assert!(
                                        rj.left >= ri.left - 0.01
                                            && rj.top >= ri.top - 0.01
                                            && rj.right <= ri.right + 0.01
                                            && rj.bottom <= ri.bottom + 0.01,
                                        "tab={tab:?} inline edit {hj:?} ({rj:?}) must stay inside composite stepper {hi:?} ({ri:?}) (has_warning={has_warning})"
                                    );
                                } else if is_stepper_inline_edit_containment(*hj, *hi) {
                                    assert!(
                                        ri.left >= rj.left - 0.01
                                            && ri.top >= rj.top - 0.01
                                            && ri.right <= rj.right + 0.01
                                            && ri.bottom <= rj.bottom + 0.01,
                                        "tab={tab:?} inline edit {hi:?} ({ri:?}) must stay inside composite stepper {hj:?} ({rj:?}) (has_warning={has_warning})"
                                    );
                                } else {
                                    assert!(
                                        !rects_overlap(*ri, *rj),
                                        "tab={tab:?} overlap between {hi:?} ({ri:?}) and {hj:?} ({rj:?}) (has_warning={has_warning})"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn panel_controls_meet_minimum_target_size_and_do_not_overlap() {
        let mut monitors = MonitorInfo::mock_monitors();
        if let Some(m) = monitors.first_mut() {
            m.is_hdr = true;
            m.supports_contrast = true;
            m.supports_volume = true;
            m.supports_power = true;
            m.supports_input = true;
        }
        let mut expanded = HashSet::new();
        expanded.insert(monitors[0].id.clone());
        let banner = PanelBanner {
            severity: BannerSeverity::Warning,
            message: "DDC/CI quarantined".to_string(),
            show_retry: true,
            quarantined_monitor_ids: vec![monitors[0].id.clone()],
        };

        for compact in [false, true] {
            let settings = AppSettings {
                compact_panel: compact,
                enable_contrast: true,
                enable_volume: true,
                enable_input_switch: true,
                enable_power: true,
                ..Default::default()
            };

            let layout = PanelLayout::compute_with_banner(
                PANEL_WIDTH_DIP,
                &monitors,
                &expanded,
                &settings,
                Some(&banner),
            );
            let targets = layout.focus_order();
            assert!(!targets.is_empty());
            for (hit, r) in &targets {
                let w = r.right - r.left;
                let h = r.bottom - r.top;
                assert!(
                    w >= MIN_TARGET_SIZE_DIP - 0.01 && h >= MIN_TARGET_SIZE_DIP - 0.01,
                    "panel compact={compact} hit={hit:?} undersized: {w}x{h} DIP"
                );
            }
            for i in 0..targets.len() {
                for j in (i + 1)..targets.len() {
                    let (hi, ri) = &targets[i];
                    let (hj, rj) = &targets[j];
                    assert!(
                        !rects_overlap(*ri, *rj),
                        "panel compact={compact} overlap between {hi:?} ({ri:?}) and {hj:?} ({rj:?})"
                    );
                }
            }
        }
    }

    #[test]
    fn footer_status_title_and_toggle_icons_convey_state_without_color() {
        let strings = PanelStrings::default();
        assert_eq!(
            panel_footer_title(WorkerStatus::Live, &strings),
            "Twinkle Tray"
        );
        assert_eq!(
            panel_footer_title(WorkerStatus::Connecting, &strings),
            "Twinkle Tray · Connecting"
        );
        assert_eq!(
            panel_footer_title(WorkerStatus::Mock, &strings),
            "Twinkle Tray · Mock"
        );
        assert_eq!(
            panel_footer_title(WorkerStatus::Disconnected, &strings),
            "Twinkle Tray · Offline"
        );

        assert_eq!(link_icon_kind(true), IconKind::Link);
        assert_eq!(link_icon_kind(false), IconKind::LinkOff);
        assert_eq!(power_icon_kind(true), IconKind::Power);
        assert_eq!(power_icon_kind(false), IconKind::PowerOff);
    }

    #[test]
    fn footer_tooltip_geometry_bridge_focus_and_two_step_escape() {
        let monitors = MonitorInfo::mock_monitors();
        let settings = AppSettings::default();
        let strings = PanelStrings::default();
        let layout = PanelLayout::compute_with_settings(
            PANEL_WIDTH_DIP,
            &monitors,
            &HashSet::new(),
            &settings,
        );

        // Tooltip rect is clamped inside panel width and positioned 5 DIP above anchor.
        let tip = layout
            .footer_tooltip_rect(&PanelHit::SettingsButton, &strings.settings_tooltip)
            .expect("settings tooltip rect");
        assert!(tip.left >= 8.0);
        assert!(tip.right <= layout.width - 8.0 + 0.01);
        assert!((layout.settings_btn.top - tip.bottom - 5.0).abs() < 0.01);

        // Pointer in the 5 DIP vertical bridge between anchor and tooltip stays in tooltip zone.
        let cx = (layout.settings_btn.left + layout.settings_btn.right) * 0.5;
        let bridge_y = tip.bottom + 2.5;
        assert!(layout.hit_test_footer_tooltip_zone(
            &PanelHit::SettingsButton,
            &strings.settings_tooltip,
            cx,
            bridge_y
        ));
        // Pointer inside tooltip rect itself stays in tooltip zone, while hit_test stays None.
        let tip_cx = (tip.left + tip.right) * 0.5;
        let tip_cy = (tip.top + tip.bottom) * 0.5;
        assert!(layout.hit_test_footer_tooltip_zone(
            &PanelHit::SettingsButton,
            &strings.settings_tooltip,
            tip_cx,
            tip_cy
        ));
        assert_eq!(layout.hit_test(tip_cx, tip_cy), PanelHit::None);

        // Focus-triggered tooltip shows when keyboard_focus_visible is true.
        let resolved = resolve_active_footer_tooltip(
            &PanelHit::None,
            &PanelHit::LinkButton,
            true,
            None,
            &strings,
        );
        assert_eq!(
            resolved,
            Some((PanelHit::LinkButton, strings.link_tooltip.as_ref()))
        );

        // Hover takes precedence over keyboard focus when both apply.
        let resolved_hover = resolve_active_footer_tooltip(
            &PanelHit::RefreshButton,
            &PanelHit::LinkButton,
            true,
            None,
            &strings,
        );
        assert_eq!(
            resolved_hover,
            Some((PanelHit::RefreshButton, strings.refresh_tooltip.as_ref()))
        );

        // Two-step Escape dismissal suppresses tooltip for the active target.
        let dismissed = resolve_active_footer_tooltip(
            &PanelHit::None,
            &PanelHit::LinkButton,
            true,
            Some(&PanelHit::LinkButton),
            &strings,
        );
        assert!(dismissed.is_none());
    }

    #[test]
    fn focus_step_and_scroll_into_view_behave_cleanly() {
        assert_eq!(step_focus_index(0, None, false), None);
        assert_eq!(step_focus_index(5, None, false), Some(0));
        assert_eq!(step_focus_index(5, None, true), Some(4));
        assert_eq!(step_focus_index(5, Some(4), false), Some(0));
        assert_eq!(step_focus_index(5, Some(0), true), Some(4));

        let viewport = rect(212.0, 66.0, 696.0, 448.0);
        // Control below viewport scrolls down.
        let below = rect(214.0, 500.0, 300.0, 524.0);
        let scrolled_down = compute_scroll_for_rect(below, viewport, 0.0, 200.0);
        assert!(scrolled_down > 0.0);
        // Control above viewport scrolls up.
        let above = rect(214.0, 10.0, 300.0, 34.0);
        let scrolled_up = compute_scroll_for_rect(above, viewport, 120.0, 200.0);
        assert!(scrolled_up < 120.0);
    }

    #[test]
    fn settings_layout_scrolls_on_all_seven_tabs_when_content_exceeds_viewport() {
        let conflicts = [false, true, false, false, false];
        for &tab in &SettingsTab::ALL {
            let layout = SettingsLayout::compute_with_options(
                MIN_SETTINGS_WIDTH_DIP,
                260.0,
                tab,
                4,
                5,
                5,
                &conflicts,
                0.0,
                false,
                true,
                1.5,
                false,
                false,
            );
            assert!(
                layout.max_scroll > 0.0,
                "expected max_scroll > 0 on tab {tab:?} when height=260 and text_scale=1.5"
            );
        }
    }

    #[test]
    fn rtl_mirror_and_slider_value_mapping_and_bcp47_normalization() {
        let r = rect(20.0, 10.0, 120.0, 40.0);
        let mirrored = mirror_rect(r, 400.0, true);
        assert!((mirrored.left - 280.0).abs() < 0.01);
        assert!((mirrored.right - 380.0).abs() < 0.01);
        assert!((mirrored.top - 10.0).abs() < 0.01);
        assert!((mirrored.bottom - 40.0).abs() < 0.01);

        let ltr_slider = SliderRect {
            track_left: 100.0,
            track_right: 300.0,
            center_y: 22.0,
            hit: rect(100.0, 10.0, 300.0, 34.0),
            is_rtl: false,
        };
        assert_eq!(ltr_slider.value_from_x(100.0), 0);
        assert_eq!(ltr_slider.value_from_x(300.0), 100);
        assert_eq!(ltr_slider.value_from_x(250.0), 75);

        let rtl_slider = SliderRect {
            is_rtl: true,
            ..ltr_slider
        };
        assert_eq!(rtl_slider.value_from_x(300.0), 0);
        assert_eq!(rtl_slider.value_from_x(100.0), 100);
        assert_eq!(rtl_slider.value_from_x(150.0), 75);

        assert_eq!(normalize_bcp47_locale("zh_Hans"), "zh-Hans");
        assert_eq!(normalize_bcp47_locale("pt-BR"), "pt-BR");
        assert_eq!(normalize_bcp47_locale("ar"), "ar");
        assert_eq!(normalize_bcp47_locale(""), "en-US");
    }

    #[test]
    fn classify_empty_states_distinguishes_zero_incompatible_and_all_hidden() {
        let mut settings = AppSettings::default();
        assert_eq!(
            classify_panel_empty_state(&[], &[], &settings),
            Some(EmptyDisplayReason::NoDisplays)
        );
        assert_eq!(
            classify_monitors_tab_empty_state(&[], &settings),
            Some(EmptyDisplayReason::NoDisplays)
        );

        let mut incompatible = MonitorInfo::mock_monitors()[0].clone();
        incompatible.disabled = true;
        assert_eq!(
            classify_panel_empty_state(&[incompatible.clone()], &[0], &settings),
            Some(EmptyDisplayReason::NoCompatibleDisplays)
        );
        assert_eq!(
            classify_monitors_tab_empty_state(&[incompatible.clone()], &settings),
            Some(EmptyDisplayReason::NoCompatibleDisplays)
        );

        // Enabling gamma fallback makes the display controllable again.
        settings.gamma_as_main_slider.push(incompatible.key.clone());
        assert_eq!(
            classify_panel_empty_state(&[incompatible.clone()], &[0], &settings),
            None
        );
        assert_eq!(
            classify_monitors_tab_empty_state(&[incompatible.clone()], &settings),
            None
        );

        // Connected displays all hidden in settings -> AllDisplaysHidden in panel.
        let monitors = MonitorInfo::mock_monitors();
        assert_eq!(
            classify_panel_empty_state(&monitors, &[], &AppSettings::default()),
            Some(EmptyDisplayReason::AllDisplaysHidden)
        );
        assert_eq!(
            classify_panel_empty_state(&monitors, &[0], &AppSettings::default()),
            None
        );
    }

    #[test]
    fn intro_layout_hit_test_focus_rtl_and_min_target_size() {
        for ts in [1.0_f32, 1.5, 2.0] {
            let (w, h) = intro_dimensions(ts);
            let ltr = IntroLayout::compute(w, h, ts, false);
            let rtl = IntroLayout::compute(w, h, ts, true);

            for layout in [&ltr, &rtl] {
                assert!(
                    (layout.open_panel_btn.bottom - layout.open_panel_btn.top)
                        >= MIN_TARGET_SIZE_DIP
                );
                assert!(
                    (layout.dismiss_btn.bottom - layout.dismiss_btn.top) >= MIN_TARGET_SIZE_DIP
                );
                let ox = (layout.open_panel_btn.left + layout.open_panel_btn.right) * 0.5;
                let oy = (layout.open_panel_btn.top + layout.open_panel_btn.bottom) * 0.5;
                assert_eq!(layout.hit_test(ox, oy), IntroHit::OpenPanel);

                let dx = (layout.dismiss_btn.left + layout.dismiss_btn.right) * 0.5;
                let dy = (layout.dismiss_btn.top + layout.dismiss_btn.bottom) * 0.5;
                assert_eq!(layout.hit_test(dx, dy), IntroHit::Dismiss);

                let order = layout.focus_order();
                assert_eq!(order.len(), 2);
                assert_eq!(order[0].0, IntroHit::OpenPanel);
                assert_eq!(order[1].0, IntroHit::Dismiss);
            }
            // RTL mirrors dismiss button to the left side.
            assert!(rtl.dismiss_btn.left < ltr.dismiss_btn.left);
        }
    }

    #[test]
    fn panel_and_settings_empty_states_and_about_links_hit_test_and_focus() {
        let mut settings = AppSettings::default();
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
        assert_eq!(
            panel_layout.empty_reason,
            Some(EmptyDisplayReason::NoCompatibleDisplays)
        );
        let link_r = panel_layout
            .empty_troubleshoot_rect
            .expect("troubleshooting link rect");
        assert!((link_r.bottom - link_r.top) >= MIN_TARGET_SIZE_DIP);
        assert_eq!(
            panel_layout.hit_test(
                (link_r.left + link_r.right) * 0.5,
                (link_r.top + link_r.bottom) * 0.5
            ),
            PanelHit::TroubleshootingLink
        );
        assert!(panel_layout
            .focus_order()
            .iter()
            .any(|(h, _)| *h == PanelHit::TroubleshootingLink));

        // AllDisplaysHidden exposes EmptyOpenSettings.
        let visible_monitors = MonitorInfo::mock_monitors();
        settings
            .hidden_displays
            .extend(visible_monitors.iter().map(|m| m.key.clone()));
        let hidden_layout = PanelLayout::compute_for_indices_with_options(
            PANEL_WIDTH_DIP,
            &visible_monitors,
            &[],
            &HashSet::new(),
            &settings,
            None,
            1.0,
            None,
            0.0,
            false,
        );
        assert_eq!(
            hidden_layout.empty_reason,
            Some(EmptyDisplayReason::AllDisplaysHidden)
        );
        let open_r = hidden_layout
            .empty_settings_rect
            .expect("open settings rect");
        assert!((open_r.bottom - open_r.top) >= MIN_TARGET_SIZE_DIP);
        assert_eq!(
            hidden_layout.hit_test(
                (open_r.left + open_r.right) * 0.5,
                (open_r.top + open_r.bottom) * 0.5
            ),
            PanelHit::EmptyOpenSettings
        );

        // Settings Monitors tab incompatible empty state exposes Retry + Troubleshooting link.
        let mon_layout = SettingsLayout::compute_with_empty_reason(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::Monitors,
            monitors.len(),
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
        let retry_r = mon_layout.monitors_retry_rect.expect("monitors retry rect");
        let mon_link_r = mon_layout
            .monitors_troubleshoot_rect
            .expect("monitors troubleshoot rect");
        assert_eq!(
            mon_layout.hit_test(
                (retry_r.left + retry_r.right) * 0.5,
                (retry_r.top + retry_r.bottom) * 0.5
            ),
            SettingsHit::MonitorsRetry
        );
        assert_eq!(
            mon_layout.hit_test(
                (mon_link_r.left + mon_link_r.right) * 0.5,
                (mon_link_r.top + mon_link_r.bottom) * 0.5
            ),
            SettingsHit::MonitorsTroubleshootingLink
        );

        // Settings About tab exposes GitHub link, Troubleshooting link, and Show Intro Guide button.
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
        for (rect_f, expected) in [
            (about_layout.about_github_link, SettingsHit::AboutGitHubLink),
            (
                about_layout.about_troubleshoot_link,
                SettingsHit::AboutTroubleshootingLink,
            ),
            (
                about_layout.about_show_intro_btn,
                SettingsHit::AboutShowIntro,
            ),
        ] {
            assert!((rect_f.bottom - rect_f.top) >= MIN_TARGET_SIZE_DIP);
            assert_eq!(
                about_layout.hit_test(
                    (rect_f.left + rect_f.right) * 0.5,
                    (rect_f.top + rect_f.bottom) * 0.5
                ),
                expected
            );
        }
        let about_order = about_layout.focus_order(&AppSettings::default());
        assert!(about_order
            .iter()
            .any(|(h, _)| *h == SettingsHit::AboutGitHubLink));
        assert!(about_order
            .iter()
            .any(|(h, _)| *h == SettingsHit::AboutTroubleshootingLink));
        assert!(about_order
            .iter()
            .any(|(h, _)| *h == SettingsHit::AboutShowIntro));
    }

    #[test]
    fn scrolled_panel_hit_test_blocks_ghost_clicks_behind_footer_and_scrolls_focus() {
        let mut monitors = MonitorInfo::mock_monitors();
        for idx in 0..6 {
            let mut m = monitors[0].clone();
            m.id = format!("mon_extra_{idx}");
            m.key = format!("key_extra_{idx}");
            m.name = format!("Extra Display {idx}");
            monitors.push(m);
        }
        let indices: Vec<usize> = (0..monitors.len()).collect();
        let settings = AppSettings::default();
        let layout = PanelLayout::compute_for_indices_with_options(
            PANEL_WIDTH_DIP,
            &monitors,
            &indices,
            &HashSet::new(),
            &settings,
            None,
            1.0,
            Some(260.0),
            0.0,
            false,
        );
        assert!(layout.max_scroll > 0.0, "panel should be scrollable");

        // Footer button remains clickable even when scrolled monitor rows extend behind footer.
        let fx = (layout.settings_btn.left + layout.settings_btn.right) * 0.5;
        let fy = (layout.settings_btn.top + layout.settings_btn.bottom) * 0.5;
        assert_eq!(layout.hit_test(fx, fy), PanelHit::SettingsButton);

        // Clicks in footer padding (outside viewport, not on a footer button) return None.
        let pad_x = layout.footer_rect.left + 8.0;
        let pad_y = (layout.footer_rect.top + layout.footer_rect.bottom) * 0.5;
        assert_eq!(layout.hit_test(pad_x, pad_y), PanelHit::None);

        // Off-screen monitor slider below viewport is rejected by hit_test.
        let last_row = layout.rows.last().expect("last row");
        assert!(last_row.brightness_slider.hit.top > layout.viewport.bottom);
        let lx = (last_row.brightness_slider.hit.left + last_row.brightness_slider.hit.right) * 0.5;
        let ly = (last_row.brightness_slider.hit.top + last_row.brightness_slider.hit.bottom) * 0.5;
        assert_eq!(layout.hit_test(lx, ly), PanelHit::None);

        // compute_scroll_for_rect brings off-screen focused slider into viewport.
        let scrolled_y = compute_scroll_for_rect(
            last_row.brightness_slider.hit,
            layout.viewport,
            layout.scroll_y,
            layout.max_scroll,
        );
        assert!(scrolled_y > 0.0);
        assert!(scrolled_y <= layout.max_scroll);
        assert!(PanelHit::SettingsButton.is_footer_button());
        assert!(!PanelHit::BrightnessSlider(last_row.monitor_id.clone()).is_footer_button());
    }

    #[test]
    fn clamp_settings_focus_preserves_reset_confirmation_transitions() {
        let settings = AppSettings::default();
        let confirm_layout = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::General,
            0,
            0,
            0,
            &[],
            0.0,
            true,
            false,
        );
        assert_eq!(
            clamp_settings_focus(SettingsHit::ResetSettings, &confirm_layout, &settings),
            SettingsHit::CancelResetSettings
        );

        let normal_layout = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::General,
            0,
            0,
            0,
            &[],
            0.0,
            false,
            false,
        );
        assert_eq!(
            clamp_settings_focus(SettingsHit::CancelResetSettings, &normal_layout, &settings),
            SettingsHit::ResetSettings
        );
        assert_eq!(
            clamp_settings_focus(SettingsHit::ConfirmResetSettings, &normal_layout, &settings),
            SettingsHit::ResetSettings
        );
    }

    #[test]
    fn settings_reflow_and_sidebar_scroll_have_no_overflow_at_225_percent_scale() {
        let settings = AppSettings::default();
        for &(w, h) in &[
            (MIN_SETTINGS_WIDTH_DIP, MIN_SETTINGS_HEIGHT_DIP),
            (SETTINGS_WIDTH_DIP, SETTINGS_HEIGHT_DIP),
        ] {
            for &ts in &[1.0_f32, 2.0, 2.25] {
                for &is_rtl in &[false, true] {
                    for &tab in &SettingsTab::ALL {
                        let layout = SettingsLayout::compute_with_sidebar_scroll(
                            w,
                            h,
                            tab,
                            2,
                            None,
                            2,
                            2,
                            &[false, true],
                            0.0,
                            0.0,
                            true,
                            false,
                            ts,
                            is_rtl,
                            false,
                        );
                        // Sidebar at 225% & 400 DIP height must allow scrolling to reach all tabs.
                        if h <= MIN_SETTINGS_HEIGHT_DIP + 1.0 && ts >= 2.25 {
                            assert!(
                                layout.sidebar_max_scroll > 0.0,
                                "sidebar should scroll at {w}x{h} scale {ts}"
                            );
                            let scrolled = SettingsLayout::compute_with_sidebar_scroll(
                                w,
                                h,
                                tab,
                                2,
                                None,
                                2,
                                2,
                                &[false, true],
                                0.0,
                                layout.sidebar_max_scroll,
                                true,
                                false,
                                ts,
                                is_rtl,
                                false,
                            );
                            let last_tab = scrolled.tab_rects[SettingsTab::ALL.len() - 1];
                            assert!(last_tab.bottom <= scrolled.sidebar_viewport.bottom + 1.0);
                        }
                        // All non-tab focus targets must stay within horizontal window bounds
                        // and meet the 24x24 DIP minimum target size.
                        for (hit, r) in layout.focus_order(&settings) {
                            assert!(
                                r.left >= -1.0 && r.right <= w + 1.0,
                                "horizontal overflow for {hit:?} at {w}x{h} scale={ts} rtl={is_rtl}: {r:?}"
                            );
                            assert!(
                                (r.right - r.left) >= MIN_TARGET_SIZE_DIP - 0.5
                                    && (r.bottom - r.top) >= MIN_TARGET_SIZE_DIP - 0.5,
                                "target too small for {hit:?}: {r:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn classic_overlay_columns_mirror_in_rtl_and_scale_with_text_scale() {
        let (w1, h1) = overlay_dimensions(2, true, 1.0);
        let (w2, h2) = overlay_dimensions(2, true, 2.25);
        assert!(w2 > w1 && h2 > h1);

        let ltr = compute_classic_overlay_columns(3, w2, h2, 2.25, false);
        let rtl = compute_classic_overlay_columns(3, w2, h2, 2.25, true);
        assert_eq!(ltr.len(), 3);
        assert_eq!(rtl.len(), 3);
        assert!(ltr[0].center_x < ltr[2].center_x);
        assert!(rtl[0].center_x > rtl[2].center_x);
        assert!((ltr[0].center_x + rtl[0].center_x - w2).abs() < 0.01);
    }

    #[test]
    fn monitor_drag_hit_test_and_insert_slot_account_for_scroll() {
        let unscrolled = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::Monitors,
            3,
            0,
            0,
            &[],
            0.0,
            false,
            false,
        );
        assert_eq!(unscrolled.monitor_cards.len(), 3);
        let c0 = &unscrolled.monitor_cards[0];
        let c2 = &unscrolled.monitor_cards[2];
        assert_eq!(
            unscrolled.hit_test(
                (c0.drag_handle.left + c0.drag_handle.right) * 0.5,
                (c0.drag_handle.top + c0.drag_handle.bottom) * 0.5,
            ),
            SettingsHit::MonitorDragHandle(0)
        );
        assert_eq!(
            unscrolled.monitor_card_index_at(c0.card.left + 4.0, c0.card.top + 4.0),
            Some(0)
        );
        assert_eq!(unscrolled.monitor_drag_insert_slot(c0.card.top - 2.0), 0);
        assert_eq!(unscrolled.monitor_drag_insert_slot(c2.card.bottom + 4.0), 3);

        let scroll = 40.0_f32.min(unscrolled.max_scroll);
        if scroll > 0.0 {
            let scrolled = SettingsLayout::compute(
                SETTINGS_WIDTH_DIP,
                SETTINGS_HEIGHT_DIP,
                SettingsTab::Monitors,
                3,
                0,
                0,
                &[],
                scroll,
                false,
                false,
            );
            assert!((scrolled.monitor_cards[0].card.top - (c0.card.top - scroll)).abs() < 0.5);
        }
    }

    #[test]
    fn settings_focus_order_unifies_all_18_steppers_and_preserves_edit_button_ordering() {
        let settings = AppSettings {
            check_time_at_startup_after_sleep: true,
            idle_detection_enabled: true,
            adjustment_times: vec![tt_core::AdjustmentTimeRule {
                time: "18:30".into(),
                brightness: 50,
                enabled: true,
                ..Default::default()
            }],
            hotkeys: vec![
                tt_core::HotkeyBinding {
                    id: "hk_set".into(),
                    name: "Dim".into(),
                    accelerator: "Ctrl+Alt+1".into(),
                    action: "set_brightness".into(),
                    brightness_value: 40,
                    enabled: true,
                    ..Default::default()
                },
                tt_core::HotkeyBinding {
                    id: "hk_vcp".into(),
                    name: "VCP".into(),
                    accelerator: "Ctrl+Alt+2".into(),
                    action: "set_vcp".into(),
                    vcp_code: Some(0x10),
                    vcp_value: Some(75),
                    enabled: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let mut seen_minus: Vec<SettingsHit> = Vec::new();

        for tab in [
            SettingsTab::General,
            SettingsTab::Monitors,
            SettingsTab::TimeAdjustments,
            SettingsTab::Hotkeys,
            SettingsTab::LightSensor,
        ] {
            let expanded_rules = if tab == SettingsTab::TimeAdjustments {
                vec![true]
            } else {
                vec![]
            };
            let layout = SettingsLayout::compute_with_empty_reason(
                SETTINGS_WIDTH_DIP,
                SETTINGS_HEIGHT_DIP,
                tab,
                1,
                None,
                settings.adjustment_times.len(),
                settings.hotkeys.len(),
                &expanded_rules,
                0.0,
                false,
                false,
                1.0,
                false,
                false,
            );
            let order = layout.focus_order(&settings);
            for (hit, _) in &order {
                assert!(
                    !matches!(
                        hit,
                        SettingsHit::ScrollPlus
                            | SettingsHit::OverlayTimeoutPlus
                            | SettingsHit::MonitorMinPlus(_)
                            | SettingsHit::MonitorMaxPlus(_)
                            | SettingsHit::TimeRuleTimePlus(_)
                            | SettingsHit::TimeRuleBrightPlus(_)
                            | SettingsHit::TimeRuleMonitorPlus(_, _)
                            | SettingsHit::SunCalcLatPlus
                            | SettingsHit::SunCalcLonPlus
                            | SettingsHit::TimeWakeWindowPlus
                            | SettingsHit::TimeIdleTimeoutPlus
                            | SettingsHit::TimeIdleBrightnessPlus
                            | SettingsHit::HotkeyPresetPlus(_)
                            | SettingsHit::HotkeyStepPlus
                            | SettingsHit::SensorMinLuxPlus
                            | SettingsHit::SensorMaxLuxPlus
                            | SettingsHit::SensorMinBrightPlus
                            | SettingsHit::SensorMaxBrightPlus
                    ),
                    "plus hit {hit:?} must not appear as a separate focus stop on {tab:?}"
                );
                if crate::a11y_tree::stepper_plus_for_minus(*hit).is_some() {
                    assert!(
                        !seen_minus.contains(hit),
                        "duplicate composite stepper {hit:?} in focus_order on {tab:?}"
                    );
                    seen_minus.push(*hit);
                }
            }

            if tab == SettingsTab::General {
                let scroll_rect = order
                    .iter()
                    .find(|(h, _)| *h == SettingsHit::ScrollMinus)
                    .map(|(_, r)| *r)
                    .expect("ScrollMinus in General focus_order");
                assert!(scroll_rect.left <= layout.scroll_minus.left.min(layout.scroll_plus.left));
                assert!(
                    scroll_rect.right >= layout.scroll_minus.right.max(layout.scroll_plus.right)
                );
            }

            if tab == SettingsTab::TimeAdjustments {
                let time_idx = order
                    .iter()
                    .position(|(h, _)| *h == SettingsHit::TimeRuleTimeMinus(0))
                    .expect("TimeRuleTimeMinus(0) present");
                assert_eq!(order[time_idx + 1].0, SettingsHit::TimeRuleEditTime(0));

                let lon_idx = order
                    .iter()
                    .position(|(h, _)| *h == SettingsHit::SunCalcLonMinus)
                    .expect("SunCalcLonMinus present");
                assert_eq!(order[lon_idx + 1].0, SettingsHit::SunCalcEditCoords);
            }

            if tab == SettingsTab::Hotkeys {
                let vcp_idx = order
                    .iter()
                    .position(|(h, _)| *h == SettingsHit::HotkeyPresetMinus(1))
                    .expect("HotkeyPresetMinus(1) present");
                assert_eq!(order[vcp_idx + 1].0, SettingsHit::HotkeyEditVcp(1));
            }
        }

        // Verify all 18 composite stepper stops appear across the 5 tabs.
        assert!(
            seen_minus.len() >= 18,
            "expected all 18 composite stepper stops, saw {}",
            seen_minus.len()
        );

        // clamp_settings_focus maps LanguageOption(_) -> LanguageSelector when closed,
        // and maps + stepper hits to their canonical - hit.
        let gen_layout = SettingsLayout::compute(
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
            SettingsTab::General,
            1,
            0,
            0,
            &[],
            0.0,
            false,
            false,
        );
        assert_eq!(
            clamp_settings_focus(SettingsHit::LanguageOption(2), &gen_layout, &settings),
            SettingsHit::LanguageSelector
        );
        assert_eq!(
            clamp_settings_focus(SettingsHit::ScrollPlus, &gen_layout, &settings),
            SettingsHit::ScrollMinus
        );
    }

    #[test]
    fn panel_and_settings_reflow_cleanly_at_high_text_scale_without_overlap_or_clipping() {
        assert_eq!(scaled_control_height(1.0), 24.0);
        assert!(scaled_control_height(2.25) >= (12.0 * 2.25 * 1.15));

        let mut flow = FlowRow::new(10.0, 20.0, 200.0, 8.0, 8.0);
        let grp = flow.place_group(
            &[30.0, 40.0],
            FlowGroupSpec {
                inner_gap: 6.0,
                height: 34.0,
            },
        );
        assert_eq!(grp.len(), 2);
        assert!((grp[0].bottom - grp[0].top - 34.0).abs() < 0.01);
        assert!((grp[1].left - grp[0].right - 6.0).abs() < 0.01);

        let monitors = MonitorInfo::mock_monitors();
        let mut settings = AppSettings::default();
        let expanded: std::collections::HashSet<String> =
            [monitors[0].id.clone()].into_iter().collect();

        for compact in [false, true] {
            settings.compact_panel = compact;
            let mut prev_inputs_h = 0.0_f32;
            for ts in [1.0_f32, 1.5, 2.0, 2.25] {
                let w = panel_width_for_text_scale(ts);
                let layout = PanelLayout::compute_for_indices_with_options(
                    w,
                    &monitors,
                    &[0, 1],
                    &expanded,
                    &settings,
                    None,
                    ts,
                    None,
                    0.0,
                    false,
                );
                assert_eq!(layout.rows.len(), 2);
                for (i, row) in layout.rows.iter().enumerate() {
                    assert!(
                        row.name_rect.top >= 0.0,
                        "negative row name_rect.top at ts={ts} compact={compact}"
                    );
                    assert!(
                        row.brightness_slider.hit.top >= 0.0,
                        "negative slider hit top at ts={ts} compact={compact}"
                    );
                    if i + 1 < layout.rows.len() {
                        assert!(
                            row.brightness_slider.hit.bottom
                                <= layout.rows[i + 1].name_rect.top + 0.5,
                            "row overlap at ts={ts} compact={compact}"
                        );
                    }
                    if let Some(lbl) = row.inputs_label_rect {
                        let h = lbl.bottom - lbl.top;
                        if ts > 1.0 {
                            assert!(
                                h >= prev_inputs_h,
                                "inputs_label_rect should grow with ts={ts}"
                            );
                        }
                        prev_inputs_h = h;
                    }
                }

                // Empty-state controls must have non-negative coordinates and stay above footer.
                let empty = PanelLayout::compute_for_indices_with_options(
                    w,
                    &[],
                    &[],
                    &expanded,
                    &settings,
                    None,
                    ts,
                    None,
                    0.0,
                    false,
                );
                if let Some(retry) = empty.empty_retry_rect {
                    assert!(retry.top >= 0.0 && retry.bottom <= empty.footer_rect.top + 0.5);
                }
                if let Some(link) = empty.empty_troubleshoot_rect {
                    assert!(link.top >= 0.0 && link.bottom <= empty.footer_rect.top + 0.5);
                }
            }
        }

        // Settings fixed-height cards, section header/divider, and scroll budgets across all tabs at 150%/200%/225%.
        let mut settings_with_items = settings.clone();
        settings_with_items
            .adjustment_times
            .push(tt_core::AdjustmentTimeRule {
                time: "21:00".to_string(),
                brightness: 50,
                enabled: true,
                sun_event: None,
                ..Default::default()
            });
        settings_with_items.hotkeys.push(tt_core::HotkeyBinding {
            id: "hk-reflow".to_string(),
            name: "VCP".to_string(),
            accelerator: "Ctrl+Alt+V".to_string(),
            action: "set_vcp".to_string(),
            enabled: true,
            vcp_code: Some(0x12),
            vcp_value: Some(50),
            ..Default::default()
        });
        let reflow_conflicts = [false];
        for &tab in &SettingsTab::ALL {
            let base = SettingsLayout::compute_with_empty_reason(
                720.0,
                500.0,
                tab,
                1,
                None,
                settings_with_items.adjustment_times.len(),
                settings_with_items.hotkeys.len(),
                &reflow_conflicts,
                0.0,
                false,
                false,
                1.0,
                false,
                false,
            );
            for (w, h) in [(560.0_f32, 400.0_f32), (720.0, 500.0)] {
                for ts in [1.5_f32, 2.0, 2.25] {
                    for is_rtl in [false, true] {
                        let layout = SettingsLayout::compute_with_empty_reason(
                            w,
                            h,
                            tab,
                            1,
                            None,
                            settings_with_items.adjustment_times.len(),
                            settings_with_items.hotkeys.len(),
                            &reflow_conflicts,
                            0.0,
                            false,
                            false,
                            ts,
                            is_rtl,
                            false,
                        );
                        assert!(layout.section_divider_y >= layout.section_title_rect.bottom - 0.5);
                        assert!(layout.viewport.top >= layout.section_divider_y - 0.5);
                        match tab {
                            SettingsTab::Features => {
                                assert!(layout.features_card_h > base.features_card_h);
                            }
                            SettingsTab::LightSensor => {
                                assert!(layout.sensor_card_h > base.sensor_card_h);
                            }
                            SettingsTab::About => {
                                assert!(layout.updates_card_h > base.updates_card_h);
                                assert!(layout.memory_card_h > base.memory_card_h);
                            }
                            _ => {}
                        }
                        let scrolled = SettingsLayout::compute_with_empty_reason(
                            w,
                            h,
                            tab,
                            1,
                            None,
                            settings_with_items.adjustment_times.len(),
                            settings_with_items.hotkeys.len(),
                            &reflow_conflicts,
                            layout.max_scroll,
                            false,
                            false,
                            ts,
                            is_rtl,
                            false,
                        );
                        let focus_items = scrolled.focus_order(&settings_with_items);
                        if let Some((last_hit, last_r)) = focus_items
                            .iter()
                            .rfind(|(hit, _)| is_scrollable_settings_hit(tab, *hit))
                        {
                            assert!(
                                last_r.bottom <= scrolled.viewport.bottom + 2.0,
                                "last scrollable control {last_hit:?} clipped at max_scroll on {tab:?} {w}x{h} ts={ts} rtl={is_rtl} (bottom={}, vp_bottom={})",
                                last_r.bottom,
                                scrolled.viewport.bottom
                            );
                        }
                        for (hit, r) in &focus_items {
                            if !is_scrollable_settings_hit(tab, *hit)
                                && !matches!(hit, SettingsHit::Tab(_))
                            {
                                assert!(
                                    r.top >= scrolled.viewport.bottom - 1.0
                                        && r.bottom <= h + 1.0,
                                    "pinned footer control {hit:?} out of bounds on {tab:?} {w}x{h} ts={ts} rtl={is_rtl} (rect={r:?}, vp_bottom={}, h={h})",
                                    scrolled.viewport.bottom
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn time_tab_override_reset_and_disabled_controls_gating() {
        let mut settings = AppSettings::default();
        settings.adjustment_times.push(tt_core::AdjustmentTimeRule {
            time: "21:00".to_string(),
            brightness: 50,
            enabled: true,
            ..Default::default()
        });
        settings.check_time_at_startup_after_sleep = false;
        settings.idle_detection_enabled = false;

        let layout = SettingsLayout::compute_with_time_flags(
            800.0,
            1200.0,
            SettingsTab::TimeAdjustments,
            2,
            None,
            &[],
            1,
            &[true],
            &[true, false],
            settings.check_time_at_startup_after_sleep,
            settings.idle_detection_enabled,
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

        // Monitor 0 has an override -> reset button present and hit-testable; Monitor 1 does not.
        let m0 = &layout.time_rows[0].monitor_rows[0];
        let m1 = &layout.time_rows[0].monitor_rows[1];
        let reset_r = m0.reset.expect("overridden monitor should have reset rect");
        assert!(m1.reset.is_none());
        assert_eq!(
            layout.hit_test(
                (reset_r.left + reset_r.right) * 0.5,
                (reset_r.top + reset_r.bottom) * 0.5,
            ),
            SettingsHit::TimeRuleMonitorReset(0, 0)
        );

        // Pause in Fullscreen toggle sits inside time_options_card, not time_idle_card.
        assert!(layout.time_pause_fs_toggle.top >= layout.time_options_card.top);
        assert!(layout.time_pause_fs_toggle.bottom <= layout.time_options_card.bottom);
        assert!(layout.time_pause_fs_toggle.bottom < layout.time_idle_card.top);

        // Disabled wake window and idle sub-controls must not hit-test or appear in focus_order.
        let center = |r: D2D_RECT_F| ((r.left + r.right) * 0.5, (r.top + r.bottom) * 0.5);
        for r in [
            layout.time_wake_window_minus,
            layout.time_wake_window_plus,
            layout.time_idle_timeout_minus,
            layout.time_idle_timeout_plus,
            layout.time_idle_bright_minus,
            layout.time_idle_bright_plus,
            layout.time_idle_fs_toggle,
            layout.time_idle_media_toggle,
        ] {
            let (cx, cy) = center(r);
            assert_eq!(layout.hit_test(cx, cy), SettingsHit::None);
        }
        let order = layout.focus_order(&settings);
        assert!(order
            .iter()
            .any(|(h, _)| *h == SettingsHit::TimeRuleMonitorReset(0, 0)));
        assert!(!order.iter().any(|(h, _)| matches!(
            h,
            SettingsHit::TimeWakeWindowMinus
                | SettingsHit::TimeIdleTimeoutMinus
                | SettingsHit::TimeIdleBrightnessMinus
                | SettingsHit::TimeToggleIdleBlockFullscreen
                | SettingsHit::TimeToggleIdleBlockMedia
        )));
    }
}
