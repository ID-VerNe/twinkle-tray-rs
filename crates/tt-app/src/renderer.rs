use std::collections::HashSet;

use tt_core::{AppSettings, BackdropMode, MonitorInfo, MonitorType, ThemeMode};
use windows::core::{w, PCWSTR};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BEZIER_SEGMENT, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW,
    D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1RenderTarget, ID2D1SolidColorBrush, ID2D1StrokeStyle,
    D2D1_CAP_STYLE_ROUND, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_LINE_JOIN_ROUND,
    D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_LIGHT,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_REGULAR,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};

use crate::ipc::WorkerStatus;
use crate::memory::MemoryStats;
use crate::theme::{with_alpha, Palette};

pub const PANEL_WIDTH_DIP: f32 = 356.0;
pub const OVERLAY_WIDTH_DIP: f32 = 216.0;
pub const SETTINGS_WIDTH_DIP: f32 = 380.0;
pub const SETTINGS_HEIGHT_DIP: f32 = 428.0;

pub const FOOTER_HEIGHT_DIP: f32 = 52.0;
const PANEL_PAD_X: f32 = 20.0;
const PANEL_PAD_TOP: f32 = 18.0;
const PANEL_PAD_BOTTOM: f32 = 12.0;
const MONITOR_ROW_HEIGHT: f32 = 70.0;
const MONITOR_CONTRAST_HEIGHT: f32 = 34.0;
const MONITOR_GAP: f32 = 10.0;
const PANEL_RADIUS: f32 = 8.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelHit {
    None,
    BrightnessSlider(usize),
    ContrastSlider(usize),
    ContrastToggle(usize),
    LinkButton,
    RefreshButton,
    SettingsButton,
    RetryButton,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsHit {
    None,
    ThemeSystem,
    ThemeDark,
    ThemeLight,
    BackdropMica,
    BackdropAcrylic,
    BackdropSolid,
    ToggleLinked,
    TogglePercentage,
    ToggleMock,
    CloseButton,
}

#[derive(Debug, Clone, Copy)]
pub struct SliderRect {
    pub hit: D2D_RECT_F,
    pub track_left: f32,
    pub track_right: f32,
    pub center_y: f32,
}

impl SliderRect {
    pub fn value_from_x(&self, x: f32) -> u8 {
        let span = (self.track_right - self.track_left).max(1.0);
        let t = ((x - self.track_left) / span).clamp(0.0, 1.0);
        (t * 100.0).round() as u8
    }
}

#[derive(Debug, Clone)]
pub struct MonitorRowLayout {
    pub index: usize,
    pub icon_center: D2D_POINT_2F,
    pub name_rect: D2D_RECT_F,
    pub badge_rect: D2D_RECT_F,
    pub contrast_toggle_rect: Option<D2D_RECT_F>,
    pub brightness_slider: SliderRect,
    pub value_rect: D2D_RECT_F,
    pub contrast_slider: Option<SliderRect>,
    pub contrast_value_rect: Option<D2D_RECT_F>,
    pub contrast_icon_center: Option<D2D_POINT_2F>,
}

#[derive(Debug, Clone)]
pub struct PanelLayout {
    pub width: f32,
    pub height: f32,
    pub rows: Vec<MonitorRowLayout>,
    pub empty_retry_rect: Option<D2D_RECT_F>,
    pub footer_rect: D2D_RECT_F,
    pub link_btn: D2D_RECT_F,
    pub refresh_btn: D2D_RECT_F,
    pub settings_btn: D2D_RECT_F,
}

impl PanelLayout {
    pub fn compute(
        width: f32,
        monitors: &[MonitorInfo],
        expanded_contrast: &HashSet<String>,
        show_percentage: bool,
    ) -> Self {
        let mut y = PANEL_PAD_TOP;
        let mut rows = Vec::with_capacity(monitors.len());
        let content_left = PANEL_PAD_X;
        let content_right = width - PANEL_PAD_X;

        if monitors.is_empty() {
            y += 96.0;
        } else {
            for (idx, m) in monitors.iter().enumerate() {
                if idx > 0 {
                    y += MONITOR_GAP;
                }
                let show_contrast = m.supports_contrast && expanded_contrast.contains(&m.id);
                let row_h = MONITOR_ROW_HEIGHT + if show_contrast { MONITOR_CONTRAST_HEIGHT } else { 0.0 };

                let icon_center = D2D_POINT_2F {
                    x: content_left + 11.0,
                    y: y + 14.0,
                };

                let right_reserve = if m.supports_contrast { 30.0 } else { 0.0 };
                let badge_w = match m.monitor_type {
                    MonitorType::DdcCi => 46.0,
                    MonitorType::Wmi => 34.0,
                    MonitorType::Hdr => 34.0,
                    MonitorType::Simulated => 34.0,
                };
                let badge_right = content_right - right_reserve;
                let badge_rect = rect(badge_right - badge_w, y + 6.0, badge_right, y + 22.0);
                let name_rect = rect(content_left + 29.0, y + 2.0, badge_rect.left - 8.0, y + 26.0);

                let contrast_toggle_rect = if m.supports_contrast {
                    Some(rect(content_right - 24.0, y + 2.0, content_right, y + 26.0))
                } else {
                    None
                };

                let slider_cy = y + 46.0;
                let val_w = if show_percentage { 52.0 } else { 0.0 };
                let slider_gap = if show_percentage { 8.0 } else { 0.0 };
                let track_left = content_left + 7.0;
                let track_right = (content_right - val_w - slider_gap - 7.0).max(track_left + 40.0);

                let brightness_slider = SliderRect {
                    hit: rect(content_left, slider_cy - 14.0, content_right - val_w - slider_gap * 0.5, slider_cy + 14.0),
                    track_left,
                    track_right,
                    center_y: slider_cy,
                };
                let value_rect = rect(content_right - val_w + 4.0, slider_cy - 16.0, content_right + 4.0, slider_cy + 16.0);

                let (contrast_slider, contrast_value_rect, contrast_icon_center) = if show_contrast {
                    let cy = y + MONITOR_ROW_HEIGHT + 13.0;
                    let c_track_left = content_left + 32.0;
                    let c_track_right = track_right;
                    (
                        Some(SliderRect {
                            hit: rect(content_left + 24.0, cy - 12.0, content_right - val_w - slider_gap * 0.5, cy + 12.0),
                            track_left: c_track_left,
                            track_right: c_track_right,
                            center_y: cy,
                        }),
                        Some(rect(content_right - val_w, cy - 12.0, content_right + 2.0, cy + 12.0)),
                        Some(D2D_POINT_2F {
                            x: content_left + 11.0,
                            y: cy,
                        }),
                    )
                } else {
                    (None, None, None)
                };

                rows.push(MonitorRowLayout {
                    index: idx,
                    icon_center,
                    name_rect,
                    badge_rect,
                    contrast_toggle_rect,
                    brightness_slider,
                    value_rect,
                    contrast_slider,
                    contrast_value_rect,
                    contrast_icon_center,
                });

                y += row_h;
            }
        }

        let empty_retry_rect = if monitors.is_empty() {
            Some(rect(width * 0.5 - 48.0, PANEL_PAD_TOP + 58.0, width * 0.5 + 48.0, PANEL_PAD_TOP + 88.0))
        } else {
            None
        };

        let footer_top = y + PANEL_PAD_BOTTOM;
        let total_height = footer_top + FOOTER_HEIGHT_DIP;
        let footer_rect = rect(0.0, footer_top, width, total_height);

        let btn_size = 32.0;
        let btn_gap = 6.0;
        let btn_top = footer_top + (FOOTER_HEIGHT_DIP - btn_size) * 0.5;
        let settings_btn = rect(
            width - 14.0 - btn_size,
            btn_top,
            width - 14.0,
            btn_top + btn_size,
        );
        let refresh_btn = rect(
            settings_btn.left - btn_gap - btn_size,
            btn_top,
            settings_btn.left - btn_gap,
            btn_top + btn_size,
        );
        let link_btn = rect(
            refresh_btn.left - btn_gap - btn_size,
            btn_top,
            refresh_btn.left - btn_gap,
            btn_top + btn_size,
        );

        Self {
            width,
            height: total_height,
            rows,
            empty_retry_rect,
            footer_rect,
            link_btn,
            refresh_btn,
            settings_btn,
        }
    }

    pub fn hit_test(&self, x: f32, y: f32) -> PanelHit {
        if hit_rect(self.link_btn, x, y) {
            return PanelHit::LinkButton;
        }
        if hit_rect(self.refresh_btn, x, y) {
            return PanelHit::RefreshButton;
        }
        if hit_rect(self.settings_btn, x, y) {
            return PanelHit::SettingsButton;
        }
        if let Some(r) = self.empty_retry_rect {
            if hit_rect(r, x, y) {
                return PanelHit::RetryButton;
            }
        }
        for row in &self.rows {
            if let Some(r) = row.contrast_toggle_rect {
                if hit_rect(r, x, y) {
                    return PanelHit::ContrastToggle(row.index);
                }
            }
            if hit_rect(row.brightness_slider.hit, x, y) {
                return PanelHit::BrightnessSlider(row.index);
            }
            if let Some(cs) = row.contrast_slider {
                if hit_rect(cs.hit, x, y) {
                    return PanelHit::ContrastSlider(row.index);
                }
            }
        }
        PanelHit::None
    }
}

#[derive(Debug, Clone)]
pub struct SettingsLayout {
    pub theme_btns: [D2D_RECT_F; 3],
    pub backdrop_btns: [D2D_RECT_F; 3],
    pub toggle_linked: D2D_RECT_F,
    pub toggle_percentage: D2D_RECT_F,
    pub toggle_mock: D2D_RECT_F,
    pub close_btn: D2D_RECT_F,
}

impl SettingsLayout {
    pub fn compute(width: f32, height: f32) -> Self {
        let pad = 20.0;
        let seg_left = width - pad - 186.0;
        let seg_w = 60.0;
        let seg_gap = 3.0;
        let theme_y = 66.0;
        let backdrop_y = 114.0;

        let make_segs = |y: f32| {
            [
                rect(seg_left, y, seg_left + seg_w, y + 30.0),
                rect(seg_left + seg_w + seg_gap, y, seg_left + seg_w * 2.0 + seg_gap, y + 30.0),
                rect(
                    seg_left + (seg_w + seg_gap) * 2.0,
                    y,
                    seg_left + seg_w * 3.0 + seg_gap * 2.0,
                    y + 30.0,
                ),
            ]
        };

        let toggle_w = 44.0;
        let toggle_h = 22.0;
        let toggle_left = width - pad - toggle_w;

        Self {
            theme_btns: make_segs(theme_y),
            backdrop_btns: make_segs(backdrop_y),
            toggle_linked: rect(toggle_left, 168.0, toggle_left + toggle_w, 168.0 + toggle_h),
            toggle_percentage: rect(toggle_left, 212.0, toggle_left + toggle_w, 212.0 + toggle_h),
            toggle_mock: rect(toggle_left, 256.0, toggle_left + toggle_w, 256.0 + toggle_h),
            close_btn: rect(width - pad - 76.0, height - 48.0, width - pad, height - 16.0),
        }
    }

    pub fn hit_test(&self, x: f32, y: f32) -> SettingsHit {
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
        if hit_rect(self.toggle_linked, x, y) {
            return SettingsHit::ToggleLinked;
        }
        if hit_rect(self.toggle_percentage, x, y) {
            return SettingsHit::TogglePercentage;
        }
        if hit_rect(self.toggle_mock, x, y) {
            return SettingsHit::ToggleMock;
        }
        if hit_rect(self.close_btn, x, y) {
            return SettingsHit::CloseButton;
        }
        SettingsHit::None
    }
}

pub struct PanelRenderState<'a> {
    pub monitors: &'a [MonitorInfo],
    pub settings: &'a AppSettings,
    pub worker_status: WorkerStatus,
    pub expanded_contrast: &'a HashSet<String>,
    pub hovered: PanelHit,
    pub active_slider: Option<(usize, bool)>, // (monitor index, is_contrast)
    pub backdrop_transparent: bool,
    pub rounded_clip: bool,
}

pub struct SettingsRenderState<'a> {
    pub settings: &'a AppSettings,
    pub self_mem: MemoryStats,
    pub worker_mem: Option<MemoryStats>,
    pub worker_status: WorkerStatus,
    pub hovered: SettingsHit,
    pub backdrop_transparent: bool,
}

pub struct RenderResources {
    pub d2d_factory: ID2D1Factory,
    pub round_stroke: ID2D1StrokeStyle,
    pub fmt_title: IDWriteTextFormat,
    pub fmt_monitor_name: IDWriteTextFormat,
    pub fmt_value: IDWriteTextFormat,
    pub fmt_value_small: IDWriteTextFormat,
    pub fmt_badge: IDWriteTextFormat,
    pub fmt_body: IDWriteTextFormat,
    pub fmt_body_semibold: IDWriteTextFormat,
    pub fmt_button: IDWriteTextFormat,
    pub fmt_overlay_val: IDWriteTextFormat,
    pub fmt_caption: IDWriteTextFormat,
}

impl RenderResources {
    pub fn new() -> windows::core::Result<Self> {
        unsafe {
            let d2d_factory: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite_factory: IDWriteFactory =
                DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

            let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                ..Default::default()
            };
            let round_stroke = d2d_factory.CreateStrokeStyle(&stroke_props, None)?;

            let fmt_title = make_text_format(
                &dwrite_factory,
                w!("Segoe UI Variable Small"),
                DWRITE_FONT_WEIGHT_LIGHT,
                13.5,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            )
            .or_else(|_| {
                make_text_format(
                    &dwrite_factory,
                    w!("Segoe UI"),
                    DWRITE_FONT_WEIGHT_REGULAR,
                    13.5,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                )
            })?;

            let fmt_monitor_name = make_text_format(
                &dwrite_factory,
                w!("Segoe UI Variable Text"),
                DWRITE_FONT_WEIGHT_NORMAL,
                14.5,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            )?;

            let fmt_value = make_text_format(
                &dwrite_factory,
                w!("Segoe UI Variable Text"),
                DWRITE_FONT_WEIGHT_NORMAL,
                22.0,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?;

            let fmt_value_small = make_text_format(
                &dwrite_factory,
                w!("Segoe UI Variable Text"),
                DWRITE_FONT_WEIGHT_NORMAL,
                15.0,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?;

            let fmt_badge = make_text_format(
                &dwrite_factory,
                w!("Segoe UI Variable Small"),
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                9.5,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?;

            let fmt_body = make_text_format(
                &dwrite_factory,
                w!("Segoe UI Variable Text"),
                DWRITE_FONT_WEIGHT_NORMAL,
                13.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            )?;

            let fmt_body_semibold = make_text_format(
                &dwrite_factory,
                w!("Segoe UI Variable Text"),
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                13.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            )?;

            let fmt_button = make_text_format(
                &dwrite_factory,
                w!("Segoe UI Variable Text"),
                DWRITE_FONT_WEIGHT_MEDIUM,
                12.5,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?;

            let fmt_overlay_val = make_text_format(
                &dwrite_factory,
                w!("Segoe UI Variable Text"),
                DWRITE_FONT_WEIGHT_NORMAL,
                13.0,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
            )?;

            let fmt_caption = make_text_format(
                &dwrite_factory,
                w!("Segoe UI Variable Small"),
                DWRITE_FONT_WEIGHT_NORMAL,
                11.5,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            )?;

            Ok(Self {
                d2d_factory,
                round_stroke,
                fmt_title,
                fmt_monitor_name,
                fmt_value,
                fmt_value_small,
                fmt_badge,
                fmt_body,
                fmt_body_semibold,
                fmt_button,
                fmt_overlay_val,
                fmt_caption,
            })
        }
    }
}

pub fn draw_brightness_panel(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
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
        let radius = if state.rounded_clip { PANEL_RADIUS } else { 0.0 };

        let bg_color = if state.backdrop_transparent {
            palette.window_bg_backdrop
        } else {
            palette.window_bg_solid
        };
        let bg_brush = match rt.CreateSolidColorBrush(&bg_color, None) {
            Ok(b) => b,
            Err(_) => return,
        };

        // Main panel surface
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

        // Subtle footer surface (Win11 bottom titlebar matching order: 100 in panel.scss)
        let footer_color = if state.backdrop_transparent {
            palette.footer_bg_backdrop
        } else {
            palette.footer_bg_solid
        };
        if let Ok(footer_brush) = rt.CreateSolidColorBrush(&footer_color, None) {
            if radius > 0.0 {
                let footer_rr = D2D1_ROUNDED_RECT {
                    rect: layout.footer_rect,
                    radiusX: radius,
                    radiusY: radius,
                };
                rt.FillRoundedRectangle(&footer_rr, &footer_brush);
                // Square off top edge of footer where it joins panel body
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

        // Footer top hairline divider
        if let Ok(div_brush) = rt.CreateSolidColorBrush(&palette.divider, None) {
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

        // Draw monitor rows or empty state
        if state.monitors.is_empty() {
            draw_empty_state(rt, res, palette, state.hovered, layout);
        } else {
            for row in &layout.rows {
                if let Some(m) = state.monitors.get(row.index) {
                    draw_monitor_row(rt, res, palette, state, row, m);
                }
            }
        }

        // Footer left: status dot + title
        let status_color = match state.worker_status {
            WorkerStatus::Live => palette.status_ok,
            WorkerStatus::Mock => palette.status_warn,
            WorkerStatus::Connecting => palette.text_muted,
            WorkerStatus::Disconnected => palette.status_err,
        };
        if let Ok(dot_brush) = rt.CreateSolidColorBrush(&status_color, None) {
            let dot_cy = layout.footer_rect.top + FOOTER_HEIGHT_DIP * 0.5;
            let dot = D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: 22.0, y: dot_cy },
                radiusX: 3.5,
                radiusY: 3.5,
            };
            rt.FillEllipse(&dot, &dot_brush);
        }

        let title_label = match state.worker_status {
            WorkerStatus::Mock => "Twinkle Tray  ·  Mock",
            WorkerStatus::Disconnected => "Twinkle Tray  ·  Offline",
            _ => "Twinkle Tray",
        };
        if let Ok(text_brush) = rt.CreateSolidColorBrush(&palette.text_secondary, None) {
            let title_rect = rect(
                33.0,
                layout.footer_rect.top,
                layout.link_btn.left - 8.0,
                layout.footer_rect.bottom,
            );
            draw_text(rt, title_label, &res.fmt_title, &title_rect, &text_brush);
        }

        // Footer right: Link, Refresh, Settings icon buttons
        let link_active = state.settings.linked_levels;
        draw_icon_button(
            rt,
            res,
            palette,
            layout.link_btn,
            state.hovered == PanelHit::LinkButton,
            link_active,
            IconKind::Link,
        );
        draw_icon_button(
            rt,
            res,
            palette,
            layout.refresh_btn,
            state.hovered == PanelHit::RefreshButton,
            false,
            IconKind::Refresh,
        );
        draw_icon_button(
            rt,
            res,
            palette,
            layout.settings_btn,
            state.hovered == PanelHit::SettingsButton,
            false,
            IconKind::Settings,
        );

        // Outer subtle inset hairline border (Win11 style)
        if let Ok(border_brush) = rt.CreateSolidColorBrush(&palette.border_hairline, None) {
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

fn draw_empty_state(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    palette: &Palette,
    hovered: PanelHit,
    layout: &PanelLayout,
) {
    unsafe {
        if let Ok(muted_brush) = rt.CreateSolidColorBrush(&palette.text_muted, None) {
            draw_vector_icon(
                rt,
                res,
                D2D_POINT_2F {
                    x: layout.width * 0.5,
                    y: PANEL_PAD_TOP + 16.0,
                },
                10.0,
                IconKind::Monitor,
                &muted_brush,
            );
        }
        if let Ok(text_brush) = rt.CreateSolidColorBrush(&palette.text_secondary, None) {
            let msg_rect = rect(20.0, PANEL_PAD_TOP + 30.0, layout.width - 20.0, PANEL_PAD_TOP + 54.0);
            let _ = res.fmt_body.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            draw_text(rt, "No monitors detected", &res.fmt_body, &msg_rect, &text_brush);
            let _ = res.fmt_body.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
        }
        if let Some(btn_rect) = layout.empty_retry_rect {
            let bg = if hovered == PanelHit::RetryButton {
                palette.button_hover
            } else {
                palette.button_bg
            };
            if let Ok(b) = rt.CreateSolidColorBrush(&bg, None) {
                let rr = D2D1_ROUNDED_RECT {
                    rect: btn_rect,
                    radiusX: 5.0,
                    radiusY: 5.0,
                };
                rt.FillRoundedRectangle(&rr, &b);
                if let Ok(border) = rt.CreateSolidColorBrush(&palette.button_border, None) {
                    rt.DrawRoundedRectangle(&rr, &border, 1.0, None);
                }
            }
            if let Ok(t) = rt.CreateSolidColorBrush(&palette.text_primary, None) {
                draw_text(rt, "Retry", &res.fmt_button, &btn_rect, &t);
            }
        }
    }
}

fn draw_monitor_row(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    palette: &Palette,
    state: &PanelRenderState<'_>,
    row: &MonitorRowLayout,
    monitor: &MonitorInfo,
) {
    unsafe {
        let locked = monitor.disabled;
        let alpha = if locked { 0.35 } else { 1.0 };

        let text_brush = match rt.CreateSolidColorBrush(&with_alpha(palette.text_primary, alpha), None) {
            Ok(b) => b,
            Err(_) => return,
        };
        let secondary_brush = match rt.CreateSolidColorBrush(&with_alpha(palette.text_secondary, alpha), None) {
            Ok(b) => b,
            Err(_) => return,
        };

        // Monitor icon
        let icon = if monitor.is_internal || monitor.monitor_type == MonitorType::Wmi {
            IconKind::Laptop
        } else {
            IconKind::Monitor
        };
        draw_vector_icon(rt, res, row.icon_center, 9.0, icon, &secondary_brush);

        // Friendly name
        draw_text(rt, &monitor.name, &res.fmt_monitor_name, &row.name_rect, &text_brush);

        // Subtle type badge
        let badge_label = if monitor.is_hdr {
            "HDR"
        } else {
            match monitor.monitor_type {
                MonitorType::DdcCi => "DDC/CI",
                MonitorType::Wmi => "WMI",
                MonitorType::Hdr => "HDR",
                MonitorType::Simulated => "SIM",
            }
        };
        if let Ok(badge_bg) = rt.CreateSolidColorBrush(&palette.badge_bg, None) {
            let rr = D2D1_ROUNDED_RECT {
                rect: row.badge_rect,
                radiusX: 4.0,
                radiusY: 4.0,
            };
            rt.FillRoundedRectangle(&rr, &badge_bg);
        }
        if let Ok(muted_brush) = rt.CreateSolidColorBrush(&palette.text_muted, None) {
            draw_text(rt, badge_label, &res.fmt_badge, &row.badge_rect, &muted_brush);
        }

        // Optional contrast expand chevron button
        if let Some(toggle_rect) = row.contrast_toggle_rect {
            let hovered = state.hovered == PanelHit::ContrastToggle(row.index);
            let expanded = state.expanded_contrast.contains(&monitor.id);
            if hovered {
                if let Ok(hb) = rt.CreateSolidColorBrush(&palette.button_hover, None) {
                    let rr = D2D1_ROUNDED_RECT {
                        rect: toggle_rect,
                        radiusX: 4.0,
                        radiusY: 4.0,
                    };
                    rt.FillRoundedRectangle(&rr, &hb);
                }
            }
            let cx = (toggle_rect.left + toggle_rect.right) * 0.5;
            let cy = (toggle_rect.top + toggle_rect.bottom) * 0.5;
            draw_vector_icon(
                rt,
                res,
                D2D_POINT_2F { x: cx, y: cy },
                5.5,
                if expanded {
                    IconKind::ChevronUp
                } else {
                    IconKind::ChevronDown
                },
                &secondary_brush,
            );
        }

        // Brightness slider
        let is_hover = state.hovered == PanelHit::BrightnessSlider(row.index);
        let is_drag = state.active_slider == Some((row.index, false));
        draw_fluent_slider(
            rt,
            palette,
            &row.brightness_slider,
            monitor.brightness,
            is_hover || is_drag,
            is_drag,
            alpha,
        );

        // Numeric brightness percentage
        if state.settings.show_percentage {
            let val_text = format!("{}", monitor.brightness);
            draw_text(rt, &val_text, &res.fmt_value, &row.value_rect, &text_brush);
        }

        // Expandable contrast row
        if let (Some(c_slider), Some(c_val_rect), Some(c_icon_pt)) =
            (row.contrast_slider, row.contrast_value_rect, row.contrast_icon_center)
        {
            draw_vector_icon(rt, res, c_icon_pt, 6.5, IconKind::Contrast, &secondary_brush);
            let c_hover = state.hovered == PanelHit::ContrastSlider(row.index);
            let c_drag = state.active_slider == Some((row.index, true));
            draw_fluent_slider(
                rt,
                palette,
                &c_slider,
                monitor.contrast,
                c_hover || c_drag,
                c_drag,
                alpha,
            );
            if state.settings.show_percentage {
                let val_text = format!("{}", monitor.contrast);
                draw_text(rt, &val_text, &res.fmt_value_small, &c_val_rect, &secondary_brush);
            }
        }
    }
}

fn draw_fluent_slider(
    rt: &ID2D1RenderTarget,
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
        let fill_x = slider.track_left + (slider.track_right - slider.track_left) * t;

        // Track background pill
        let track_rect = rect(
            slider.track_left,
            slider.center_y - track_half,
            slider.track_right,
            slider.center_y + track_half,
        );
        if let Ok(track_brush) = rt.CreateSolidColorBrush(&with_alpha(palette.track_bg, palette.track_bg.a * alpha), None) {
            let rr = D2D1_ROUNDED_RECT {
                rect: track_rect,
                radiusX: track_half,
                radiusY: track_half,
            };
            rt.FillRoundedRectangle(&rr, &track_brush);
        }

        // Progress fill pill
        let fill_rect = rect(
            slider.track_left,
            slider.center_y - track_half,
            fill_x.max(slider.track_left),
            slider.center_y + track_half,
        );
        let fill_col = if hovered {
            palette.accent_hover
        } else {
            palette.accent_fill
        };
        if let Ok(fill_brush) = rt.CreateSolidColorBrush(&with_alpha(fill_col, alpha), None) {
            let rr = D2D1_ROUNDED_RECT {
                rect: fill_rect,
                radiusX: track_half,
                radiusY: track_half,
            };
            rt.FillRoundedRectangle(&rr, &fill_brush);

            // Soft thumb drop shadow
            if let Ok(shadow_brush) = rt.CreateSolidColorBrush(&with_alpha(palette.thumb_shadow, palette.thumb_shadow.a * alpha), None) {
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

            // Outer thumb border ring (Win11: 10px inner + 4px border = 18px diameter)
            let outer_r = 9.0;
            if let Ok(border_brush) = rt.CreateSolidColorBrush(&with_alpha(palette.thumb_border, alpha), None) {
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

            // Inner accent dot (expands on hover, slightly tightens on active drag)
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

pub fn draw_overlay(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    palette: &Palette,
    monitors: &[MonitorInfo],
    width: f32,
    height: f32,
) {
    unsafe {
        let clear = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        rt.Clear(Some(&clear));

        let full = rect(0.0, 0.0, width, height);
        let rr = D2D1_ROUNDED_RECT {
            rect: full,
            radiusX: 8.0,
            radiusY: 8.0,
        };
        if let Ok(bg) = rt.CreateSolidColorBrush(&palette.overlay_bg, None) {
            rt.FillRoundedRectangle(&rr, &bg);
        }
        if let Ok(border) = rt.CreateSolidColorBrush(&palette.border_hairline, None) {
            let inset = D2D1_ROUNDED_RECT {
                rect: rect(0.5, 0.5, width - 0.5, height - 0.5),
                radiusX: 8.0,
                radiusY: 8.0,
            };
            rt.DrawRoundedRectangle(&inset, &border, 1.0, None);
        }

        let text_brush = match rt.CreateSolidColorBrush(&palette.text_primary, None) {
            Ok(b) => b,
            Err(_) => return,
        };
        let sec_brush = match rt.CreateSolidColorBrush(&palette.text_secondary, None) {
            Ok(b) => b,
            Err(_) => return,
        };
        let track_brush = match rt.CreateSolidColorBrush(&palette.track_bg, None) {
            Ok(b) => b,
            Err(_) => return,
        };
        let fill_brush = match rt.CreateSolidColorBrush(&palette.accent_fill, None) {
            Ok(b) => b,
            Err(_) => return,
        };

        let mut y = 12.0;
        for m in monitors {
            let cy = y + 14.0;
            let icon = if m.is_internal || m.monitor_type == MonitorType::Wmi {
                IconKind::Laptop
            } else {
                IconKind::Monitor
            };
            draw_vector_icon(rt, res, D2D_POINT_2F { x: 22.0, y: cy }, 6.5, icon, &sec_brush);

            let bar_left = 40.0;
            let bar_right = width - 48.0;
            let t = (m.brightness as f32 / 100.0).clamp(0.0, 1.0);
            let fill_x = bar_left + (bar_right - bar_left) * t;
            let tr = D2D1_ROUNDED_RECT {
                rect: rect(bar_left, cy - 2.0, bar_right, cy + 2.0),
                radiusX: 2.0,
                radiusY: 2.0,
            };
            rt.FillRoundedRectangle(&tr, &track_brush);
            let fr = D2D1_ROUNDED_RECT {
                rect: rect(bar_left, cy - 2.0, fill_x, cy + 2.0),
                radiusX: 2.0,
                radiusY: 2.0,
            };
            rt.FillRoundedRectangle(&fr, &fill_brush);

            let val_rect = rect(bar_right + 4.0, y, width - 14.0, y + 28.0);
            draw_text(rt, &format!("{}", m.brightness), &res.fmt_overlay_val, &val_rect, &text_brush);
            y += 28.0;
        }
    }
}

pub fn draw_settings_window(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    palette: &Palette,
    state: &SettingsRenderState<'_>,
    width: f32,
    height: f32,
) {
    unsafe {
        let layout = SettingsLayout::compute(width, height);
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
        if let Ok(bg) = rt.CreateSolidColorBrush(&bg_color, None) {
            rt.FillRectangle(&rect(0.0, 0.0, width, height), &bg);
        }

        let text_brush = match rt.CreateSolidColorBrush(&palette.text_primary, None) {
            Ok(b) => b,
            Err(_) => return,
        };
        let sec_brush = match rt.CreateSolidColorBrush(&palette.text_secondary, None) {
            Ok(b) => b,
            Err(_) => return,
        };
        let muted_brush = match rt.CreateSolidColorBrush(&palette.text_muted, None) {
            Ok(b) => b,
            Err(_) => return,
        };

        // Header
        draw_text(
            rt,
            "Twinkle Tray Settings",
            &res.fmt_monitor_name,
            &rect(20.0, 16.0, width - 20.0, 44.0),
            &text_brush,
        );
        if let Ok(div) = rt.CreateSolidColorBrush(&palette.divider, None) {
            rt.DrawLine(
                D2D_POINT_2F { x: 20.0, y: 50.0 },
                D2D_POINT_2F { x: width - 20.0, y: 50.0 },
                &div,
                1.0,
                None,
            );
        }

        // Theme row
        draw_text(rt, "Theme", &res.fmt_body, &rect(20.0, 66.0, 150.0, 96.0), &text_brush);
        let theme_labels = ["System", "Dark", "Light"];
        let theme_active = [
            state.settings.theme == ThemeMode::System,
            state.settings.theme == ThemeMode::Dark,
            state.settings.theme == ThemeMode::Light,
        ];
        let theme_hits = [
            SettingsHit::ThemeSystem,
            SettingsHit::ThemeDark,
            SettingsHit::ThemeLight,
        ];
        for i in 0..3 {
            draw_segment_button(
                rt,
                res,
                palette,
                layout.theme_btns[i],
                theme_labels[i],
                theme_active[i],
                state.hovered == theme_hits[i],
            );
        }

        // Backdrop row
        draw_text(rt, "Backdrop", &res.fmt_body, &rect(20.0, 114.0, 150.0, 144.0), &text_brush);
        let bd_labels = ["Mica", "Acrylic", "Solid"];
        let bd_active = [
            state.settings.backdrop == BackdropMode::Mica,
            state.settings.backdrop == BackdropMode::Acrylic,
            state.settings.backdrop == BackdropMode::Solid,
        ];
        let bd_hits = [
            SettingsHit::BackdropMica,
            SettingsHit::BackdropAcrylic,
            SettingsHit::BackdropSolid,
        ];
        for i in 0..3 {
            draw_segment_button(
                rt,
                res,
                palette,
                layout.backdrop_btns[i],
                bd_labels[i],
                bd_active[i],
                state.hovered == bd_hits[i],
            );
        }

        // Toggle rows
        draw_text(rt, "Linked Brightness", &res.fmt_body, &rect(20.0, 164.0, 260.0, 194.0), &text_brush);
        draw_toggle(rt, palette, layout.toggle_linked, state.settings.linked_levels, state.hovered == SettingsHit::ToggleLinked);

        draw_text(rt, "Show Percentage", &res.fmt_body, &rect(20.0, 208.0, 260.0, 238.0), &text_brush);
        draw_toggle(rt, palette, layout.toggle_percentage, state.settings.show_percentage, state.hovered == SettingsHit::TogglePercentage);

        draw_text(rt, "Use Mock Monitors", &res.fmt_body, &rect(20.0, 252.0, 260.0, 282.0), &text_brush);
        draw_toggle(rt, palette, layout.toggle_mock, state.settings.use_mock_monitors, state.hovered == SettingsHit::ToggleMock);

        // Live Memory Footprint card
        let card_rect = rect(20.0, 296.0, width - 20.0, 368.0);
        if let Ok(card_bg) = rt.CreateSolidColorBrush(&palette.card_bg, None) {
            let rr = D2D1_ROUNDED_RECT {
                rect: card_rect,
                radiusX: 6.0,
                radiusY: 6.0,
            };
            rt.FillRoundedRectangle(&rr, &card_bg);
            if let Ok(border) = rt.CreateSolidColorBrush(&palette.button_border, None) {
                rt.DrawRoundedRectangle(&rr, &border, 1.0, None);
            }
        }
        draw_text(
            rt,
            "Memory Footprint (Live)",
            &res.fmt_body_semibold,
            &rect(32.0, 304.0, width - 32.0, 326.0),
            &text_brush,
        );
        let worker_ws = match state.worker_mem {
            Some(m) => format!("{:.2} MB", m.working_set_mb),
            None => match state.worker_status {
                WorkerStatus::Mock => "fallback".to_string(),
                _ => "n/a".to_string(),
            },
        };
        let total_ws = state.self_mem.working_set_mb
            + state.worker_mem.map(|m| m.working_set_mb).unwrap_or(0.0);
        let line1 = format!(
            "UI (twinkle-tray-rs): {:.2} MB WS  ({:.2} MB priv)",
            state.self_mem.working_set_mb, state.self_mem.private_mb
        );
        let line2 = format!("Worker (tt-monitor): {}  ·  Total: {:.2} MB WS", worker_ws, total_ws);
        draw_text(rt, &line1, &res.fmt_caption, &rect(32.0, 326.0, width - 32.0, 345.0), &sec_brush);
        draw_text(rt, &line2, &res.fmt_caption, &rect(32.0, 344.0, width - 32.0, 362.0), &muted_brush);

        // Hotkey hint + Close button
        draw_text(
            rt,
            "Hotkeys: Ctrl+Alt+Up / Down",
            &res.fmt_caption,
            &rect(20.0, height - 48.0, 240.0, height - 16.0),
            &muted_brush,
        );
        draw_segment_button(
            rt,
            res,
            palette,
            layout.close_btn,
            "Close",
            false,
            state.hovered == SettingsHit::CloseButton,
        );
    }
}

fn draw_segment_button(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    palette: &Palette,
    r: D2D_RECT_F,
    label: &str,
    active: bool,
    hovered: bool,
) {
    unsafe {
        let bg = if active {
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
        if let Ok(b) = rt.CreateSolidColorBrush(&bg, None) {
            rt.FillRoundedRectangle(&rr, &b);
        }
        if !active {
            if let Ok(border) = rt.CreateSolidColorBrush(&palette.button_border, None) {
                rt.DrawRoundedRectangle(&rr, &border, 1.0, None);
            }
        }
        let fg = if active {
            if palette.is_dark {
                D2D1_COLOR_F { r: 0.08, g: 0.08, b: 0.08, a: 1.0 }
            } else {
                D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }
            }
        } else {
            palette.text_primary
        };
        if let Ok(t) = rt.CreateSolidColorBrush(&fg, None) {
            draw_text(rt, label, &res.fmt_button, &r, &t);
        }
    }
}

fn draw_toggle(
    rt: &ID2D1RenderTarget,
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
            if let Ok(b) = rt.CreateSolidColorBrush(&col, None) {
                rt.FillRoundedRectangle(&rr, &b);
            }
            let knob_col = if palette.is_dark {
                D2D1_COLOR_F { r: 0.08, g: 0.08, b: 0.08, a: 1.0 }
            } else {
                D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }
            };
            if let Ok(kb) = rt.CreateSolidColorBrush(&knob_col, None) {
                let knob = D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: r.right - radius,
                        y: r.top + radius,
                    },
                    radiusX: if hovered { 7.0 } else { 6.0 },
                    radiusY: if hovered { 7.0 } else { 6.0 },
                };
                rt.FillEllipse(&knob, &kb);
            }
        } else {
            if let Ok(b) = rt.CreateSolidColorBrush(&palette.toggle_off_bg, None) {
                rt.FillRoundedRectangle(&rr, &b);
            }
            if let Ok(border) = rt.CreateSolidColorBrush(&palette.toggle_off_border, None) {
                rt.DrawRoundedRectangle(&rr, &border, 1.0, None);
            }
            if let Ok(kb) = rt.CreateSolidColorBrush(&palette.text_secondary, None) {
                let knob = D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: r.left + radius,
                        y: r.top + radius,
                    },
                    radiusX: if hovered { 7.0 } else { 6.0 },
                    radiusY: if hovered { 7.0 } else { 6.0 },
                };
                rt.FillEllipse(&knob, &kb);
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum IconKind {
    Monitor,
    Laptop,
    Link,
    Refresh,
    Settings,
    Contrast,
    ChevronDown,
    ChevronUp,
}

fn draw_icon_button(
    rt: &ID2D1RenderTarget,
    res: &RenderResources,
    palette: &Palette,
    r: D2D_RECT_F,
    hovered: bool,
    active: bool,
    icon: IconKind,
) {
    unsafe {
        if active {
            if let Ok(ab) = rt.CreateSolidColorBrush(&palette.button_active_bg, None) {
                let rr = D2D1_ROUNDED_RECT {
                    rect: r,
                    radiusX: 5.0,
                    radiusY: 5.0,
                };
                rt.FillRoundedRectangle(&rr, &ab);
            }
        } else if hovered {
            if let Ok(hb) = rt.CreateSolidColorBrush(&palette.button_hover, None) {
                let rr = D2D1_ROUNDED_RECT {
                    rect: r,
                    radiusX: 5.0,
                    radiusY: 5.0,
                };
                rt.FillRoundedRectangle(&rr, &hb);
            }
        }
        let col = if active {
            palette.accent_text
        } else if hovered {
            palette.text_primary
        } else {
            palette.text_secondary
        };
        if let Ok(brush) = rt.CreateSolidColorBrush(&col, None) {
            let cx = (r.left + r.right) * 0.5;
            let cy = (r.top + r.bottom) * 0.5;
            draw_vector_icon(rt, res, D2D_POINT_2F { x: cx, y: cy }, 8.0, icon, &brush);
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
                    rect: rect(cx - radius, cy - radius * 0.72, cx + radius, cy + radius * 0.42),
                    radiusX: 1.5,
                    radiusY: 1.5,
                };
                rt.DrawRoundedRectangle(&screen, brush, sw, Some(&res.round_stroke));
                rt.DrawLine(
                    D2D_POINT_2F { x: cx, y: cy + radius * 0.42 },
                    D2D_POINT_2F { x: cx, y: cy + radius * 0.78 },
                    brush,
                    sw,
                    Some(&res.round_stroke),
                );
                rt.DrawLine(
                    D2D_POINT_2F { x: cx - radius * 0.45, y: cy + radius * 0.78 },
                    D2D_POINT_2F { x: cx + radius * 0.45, y: cy + radius * 0.78 },
                    brush,
                    sw,
                    Some(&res.round_stroke),
                );
            }
            IconKind::Laptop => {
                let screen = D2D1_ROUNDED_RECT {
                    rect: rect(cx - radius * 0.85, cy - radius * 0.68, cx + radius * 0.85, cy + radius * 0.36),
                    radiusX: 1.2,
                    radiusY: 1.2,
                };
                rt.DrawRoundedRectangle(&screen, brush, sw, Some(&res.round_stroke));
                rt.DrawLine(
                    D2D_POINT_2F { x: cx - radius * 1.05, y: cy + radius * 0.62 },
                    D2D_POINT_2F { x: cx + radius * 1.05, y: cy + radius * 0.62 },
                    brush,
                    sw * 1.15,
                    Some(&res.round_stroke),
                );
            }
            IconKind::Link => {
                // Two interlocking rounded chain links tilted subtly
                let left = D2D1_ROUNDED_RECT {
                    rect: rect(cx - radius * 0.92, cy - radius * 0.35, cx + radius * 0.12, cy + radius * 0.45),
                    radiusX: radius * 0.4,
                    radiusY: radius * 0.4,
                };
                let right = D2D1_ROUNDED_RECT {
                    rect: rect(cx - radius * 0.12, cy - radius * 0.45, cx + radius * 0.92, cy + radius * 0.35),
                    radiusX: radius * 0.4,
                    radiusY: radius * 0.4,
                };
                rt.DrawRoundedRectangle(&left, brush, sw, Some(&res.round_stroke));
                rt.DrawRoundedRectangle(&right, brush, sw, Some(&res.round_stroke));
            }
            IconKind::Refresh => {
                let r = radius * 0.78;
                // Clean clockwise circular arc opening in the upper-right quadrant (between ~1:30 and 3:00).
                if let Ok(path) = res.d2d_factory.CreatePathGeometry() {
                    if let Ok(sink) = path.Open() {
                        let start_deg = 25.0f32;
                        let sweep_deg = 290.0f32;
                        let segs = 20usize;
                        for i in 0..=segs {
                            let ang = (start_deg + sweep_deg * (i as f32 / segs as f32)).to_radians();
                            let pt = D2D_POINT_2F {
                                x: cx + r * ang.cos(),
                                y: cy + r * ang.sin(),
                            };
                            if i == 0 {
                                sink.BeginFigure(pt, D2D1_FIGURE_BEGIN_HOLLOW);
                            } else {
                                sink.AddLine(pt);
                            }
                        }
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                        let _ = sink.Close();
                        rt.DrawGeometry(&path, brush, sw, Some(&res.round_stroke));
                    }
                }
                // Arrowhead at the end of the arc (~315 deg = upper-right) pointing down-right along tangent.
                let end_ang = (25.0f32 + 290.0f32).to_radians();
                let ex = cx + r * end_ang.cos();
                let ey = cy + r * end_ang.sin();
                rt.DrawLine(
                    D2D_POINT_2F { x: ex, y: ey - radius * 0.36 },
                    D2D_POINT_2F { x: ex, y: ey },
                    brush,
                    sw,
                    Some(&res.round_stroke),
                );
                rt.DrawLine(
                    D2D_POINT_2F { x: ex - radius * 0.36, y: ey },
                    D2D_POINT_2F { x: ex, y: ey },
                    brush,
                    sw,
                    Some(&res.round_stroke),
                );
            }
            IconKind::Settings => {
                // Clean gear ring + 8 radial teeth
                let outer_r = radius * 0.62;
                let inner_r = radius * 0.30;
                let ring = D2D1_ELLIPSE {
                    point: center,
                    radiusX: outer_r,
                    radiusY: outer_r,
                };
                let hole = D2D1_ELLIPSE {
                    point: center,
                    radiusX: inner_r,
                    radiusY: inner_r,
                };
                rt.DrawEllipse(&ring, brush, sw, Some(&res.round_stroke));
                rt.DrawEllipse(&hole, brush, sw * 0.9, Some(&res.round_stroke));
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
                let circle = D2D1_ELLIPSE {
                    point: center,
                    radiusX: radius,
                    radiusY: radius,
                };
                rt.DrawEllipse(&circle, brush, sw, None);
                if let Ok(path) = res.d2d_factory.CreatePathGeometry() {
                    if let Ok(sink) = path.Open() {
                        let k = 0.552_284_8 * radius;
                        sink.BeginFigure(D2D_POINT_2F { x: cx, y: cy - radius }, D2D1_FIGURE_BEGIN_FILLED);
                        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                            point1: D2D_POINT_2F { x: cx + k, y: cy - radius },
                            point2: D2D_POINT_2F { x: cx + radius, y: cy - k },
                            point3: D2D_POINT_2F { x: cx + radius, y: cy },
                        });
                        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                            point1: D2D_POINT_2F { x: cx + radius, y: cy + k },
                            point2: D2D_POINT_2F { x: cx + k, y: cy + radius },
                            point3: D2D_POINT_2F { x: cx, y: cy + radius },
                        });
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                        let _ = sink.Close();
                        rt.FillGeometry(&path, brush, None);
                    }
                }
            }
            IconKind::ChevronDown => {
                rt.DrawLine(
                    D2D_POINT_2F { x: cx - radius * 0.8, y: cy - radius * 0.35 },
                    D2D_POINT_2F { x: cx, y: cy + radius * 0.4 },
                    brush,
                    sw,
                    Some(&res.round_stroke),
                );
                rt.DrawLine(
                    D2D_POINT_2F { x: cx, y: cy + radius * 0.4 },
                    D2D_POINT_2F { x: cx + radius * 0.8, y: cy - radius * 0.35 },
                    brush,
                    sw,
                    Some(&res.round_stroke),
                );
            }
            IconKind::ChevronUp => {
                rt.DrawLine(
                    D2D_POINT_2F { x: cx - radius * 0.8, y: cy + radius * 0.35 },
                    D2D_POINT_2F { x: cx, y: cy - radius * 0.4 },
                    brush,
                    sw,
                    Some(&res.round_stroke),
                );
                rt.DrawLine(
                    D2D_POINT_2F { x: cx, y: cy - radius * 0.4 },
                    D2D_POINT_2F { x: cx + radius * 0.8, y: cy + radius * 0.35 },
                    brush,
                    sw,
                    Some(&res.round_stroke),
                );
            }
        }
    }
}

fn make_text_format(
    factory: &IDWriteFactory,
    font_family: PCWSTR,
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
    size: f32,
    align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
) -> windows::core::Result<IDWriteTextFormat> {
    unsafe {
        let fmt = factory.CreateTextFormat(
            font_family,
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("en-us"),
        )?;
        fmt.SetTextAlignment(align)?;
        fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        Ok(fmt)
    }
}

fn draw_text(
    rt: &ID2D1RenderTarget,
    text: &str,
    fmt: &IDWriteTextFormat,
    layout_rect: &D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
) {
    let utf16: Vec<u16> = text.encode_utf16().collect();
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
