use std::collections::HashSet;
use std::path::Path;

use tt_core::{AdjustmentTimeRule, AppSettings, HotkeyBinding, MonitorInfo, ThemeMode};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::GENERIC_WRITE;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1RenderTarget, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppPBGRA,
    IWICImagingFactory, WICBitmapCacheOnDemand, WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};

use crate::ipc::WorkerStatus;
use crate::memory::{current_process_memory, MemoryStats};
use crate::renderer::{
    draw_brightness_panel, draw_overlay, draw_settings_window, overlay_dimensions, BrushCache,
    PanelHit, PanelLayout, PanelRenderState, PanelStrings, RenderResources, SettingsHit,
    SettingsLayout, SettingsRenderState, SettingsTab, UpdateViewState, PANEL_WIDTH_DIP,
    SETTINGS_HEIGHT_DIP, SETTINGS_WIDTH_DIP,
};
use crate::theme::{build_palette, is_windows_11, read_windows_accent_color, resolve_is_dark};

pub fn render_panel_preview(
    output_path: &Path,
    theme_override: Option<ThemeMode>,
    expand_features: bool,
) -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = render_panel_inner(output_path, theme_override, expand_features);
        CoUninitialize();
        result
    }
}

pub fn render_settings_preview(
    output_path: &Path,
    theme_override: Option<ThemeMode>,
    tab: SettingsTab,
) -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = render_settings_inner(
            output_path,
            theme_override,
            tab,
            PanelStrings::default(),
            false,
        );
        CoUninitialize();
        result
    }
}

#[allow(dead_code)]
pub fn render_settings_preview_with_strings(
    output_path: &Path,
    theme_override: Option<ThemeMode>,
    tab: SettingsTab,
    strings: PanelStrings,
    extra_monitor: bool,
) -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result =
            render_settings_inner(output_path, theme_override, tab, strings, extra_monitor);
        CoUninitialize();
        result
    }
}

pub fn render_overlay_preview(
    output_path: &Path,
    theme_override: Option<ThemeMode>,
    classic: bool,
) -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = render_overlay_inner(output_path, theme_override, classic);
        CoUninitialize();
        result
    }
}

fn demo_settings(theme_override: Option<ThemeMode>) -> AppSettings {
    let mut settings = AppSettings::default();
    if let Some(t) = theme_override {
        settings.theme = t;
    }
    settings.adjustment_times = vec![
        AdjustmentTimeRule {
            time: "08:00".to_string(),
            brightness: 85,
            enabled: true,
            ..Default::default()
        },
        AdjustmentTimeRule {
            time: "sunset".to_string(),
            brightness: 45,
            enabled: true,
            ..Default::default()
        },
        AdjustmentTimeRule {
            time: "22:30".to_string(),
            brightness: 20,
            enabled: false,
            ..Default::default()
        },
    ];
    settings.hotkeys = vec![
        HotkeyBinding {
            id: "hk_up".to_string(),
            name: "Increase Brightness".to_string(),
            accelerator: "Ctrl+Alt+Up".to_string(),
            action: "brightness_up".to_string(),
            enabled: true,
            ..Default::default()
        },
        HotkeyBinding {
            id: "hk_down".to_string(),
            name: "Decrease Brightness".to_string(),
            accelerator: "Ctrl+Alt+Down".to_string(),
            action: "brightness_down".to_string(),
            enabled: true,
            ..Default::default()
        },
        HotkeyBinding {
            id: "hk_cycle".to_string(),
            name: "Cycle Presets".to_string(),
            accelerator: "Ctrl+Alt+B".to_string(),
            action: "cycle_brightness".to_string(),
            enabled: true,
            cycle_presets: vec![25, 50, 80, 100],
            ..Default::default()
        },
    ];
    settings
}

unsafe fn render_panel_inner(
    output_path: &Path,
    theme_override: Option<ThemeMode>,
    expand_features: bool,
) -> windows::core::Result<()> {
    let res = RenderResources::new()?;
    let settings = demo_settings(theme_override);
    let palette = build_palette(
        resolve_is_dark(settings.theme),
        is_windows_11(),
        read_windows_accent_color(),
    );

    let mut monitors = MonitorInfo::mock_monitors();
    if expand_features {
        if let Some(first) = monitors.first_mut() {
            first.is_hdr = true;
            first.sdr_white_level_nits = Some(240.0);
        }
    }

    let mut expanded = HashSet::new();
    if expand_features {
        if let Some(first) = monitors.first() {
            expanded.insert(first.id.clone());
        }
    }

    let layout =
        PanelLayout::compute_with_settings(PANEL_WIDTH_DIP, &monitors, &expanded, &settings);
    let strings = PanelStrings::default();

    render_to_png(&res, output_path, layout.width, layout.height, |rt| {
        let mut brushes = BrushCache::new();
        let state = PanelRenderState {
            monitors: &monitors,
            visible_indices: None,
            settings: &settings,
            worker_status: WorkerStatus::Mock,
            expanded_features: &expanded,
            hovered: &PanelHit::None,
            focused: &PanelHit::None,
            keyboard_focus_visible: false,
            tooltip_dismissed_for: None,
            active_slider: None,
            backdrop_transparent: false,
            rounded_clip: true,
            banner: None,
            strings: &strings,
        };
        draw_brightness_panel(rt, &res, &mut brushes, &palette, &state, &layout);
    })
}

unsafe fn render_settings_inner(
    output_path: &Path,
    theme_override: Option<ThemeMode>,
    tab: SettingsTab,
    strings: PanelStrings,
    extra_monitor: bool,
) -> windows::core::Result<()> {
    let res = RenderResources::new()?;
    let settings = demo_settings(theme_override);
    let palette = build_palette(
        resolve_is_dark(settings.theme),
        is_windows_11(),
        read_windows_accent_color(),
    );
    let mut monitors = MonitorInfo::mock_monitors();
    if extra_monitor {
        let mut m3 = monitors[0].clone();
        m3.id = "DISPLAY\\PHL0999\\3".to_string();
        m3.key = "PHL0999_3".to_string();
        m3.name = "242B1 (Secondary)".to_string();
        m3.brightness = 40;
        monitors.push(m3);
    }
    let self_mem = current_process_memory();
    let worker_mem = Some(MemoryStats {
        working_set_mb: 6.42,
        private_mb: 1.18,
    });

    let layout = SettingsLayout::compute(
        SETTINGS_WIDTH_DIP,
        SETTINGS_HEIGHT_DIP,
        tab,
        monitors.len(),
        settings.adjustment_times.len(),
        settings.hotkeys.len(),
        &[],
        0.0,
        false,
        false,
    );

    render_to_png(
        &res,
        output_path,
        SETTINGS_WIDTH_DIP,
        SETTINGS_HEIGHT_DIP,
        |rt| {
            let mut brushes = BrushCache::new();
            let state = SettingsRenderState {
                settings: &settings,
                monitors: &monitors,
                active_tab: tab,
                self_mem,
                worker_mem,
                worker_status: WorkerStatus::Mock,
                current_lux: Some(285.0),
                hovered: SettingsHit::None,
                focused: SettingsHit::None,
                keyboard_focus_visible: false,
                backdrop_transparent: false,
                update: UpdateViewState {
                    app_version: "2026.1229.181200",
                    storage_path: "%LOCALAPPDATA%\\TwinkleTrayRs",
                    status_text: "Up to date (latest checked just now)",
                    button_label: "Check for updates",
                    progress: None,
                    action_enabled: true,
                },
                report_status: None,
                settings_warning: None,
                capturing_hotkey: None,
                hotkey_statuses: &[],
                strings: &strings,
            };
            draw_settings_window(rt, &res, &mut brushes, &palette, &state, &layout);
        },
    )
}

unsafe fn render_overlay_inner(
    output_path: &Path,
    theme_override: Option<ThemeMode>,
    classic: bool,
) -> windows::core::Result<()> {
    let res = RenderResources::new()?;
    let settings = demo_settings(theme_override);
    let palette = build_palette(
        resolve_is_dark(settings.theme),
        is_windows_11(),
        read_windows_accent_color(),
    );
    let monitors = MonitorInfo::mock_monitors();
    let (width, height) = overlay_dimensions(monitors.len(), classic);

    render_to_png(&res, output_path, width, height, |rt| {
        let mut brushes = BrushCache::new();
        draw_overlay(
            rt,
            &res,
            &mut brushes,
            &palette,
            &monitors,
            width,
            height,
            classic,
        );
    })
}

unsafe fn render_to_png<F>(
    res: &RenderResources,
    output_path: &Path,
    dip_w: f32,
    dip_h: f32,
    draw: F,
) -> windows::core::Result<()>
where
    F: FnOnce(&ID2D1RenderTarget),
{
    let wic: IWICImagingFactory =
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;

    let scale = 2.0f32;
    let dpi = 96.0 * scale;
    let px_w = (dip_w * scale).ceil() as u32;
    let px_h = (dip_h * scale).ceil() as u32;

    let mut fmt = GUID_WICPixelFormat32bppPBGRA;
    let bitmap = wic.CreateBitmap(px_w, px_h, &fmt, WICBitmapCacheOnDemand)?;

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

    let rt = res
        .d2d_factory
        .CreateWicBitmapRenderTarget(&bitmap, &rt_props)?;
    rt.BeginDraw();
    draw(&rt);
    rt.EndDraw(None, None)?;

    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }

    let stream = wic.CreateStream()?;
    let wide_path = HSTRING::from(output_path.as_os_str());
    stream.InitializeFromFilename(PCWSTR(wide_path.as_ptr()), GENERIC_WRITE.0)?;

    let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
    encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;

    let mut frame = None;
    let mut props = None;
    encoder.CreateNewFrame(&mut frame, &mut props)?;
    let frame = frame.expect("WIC frame creation returned None");
    frame.Initialize(None)?;
    frame.SetSize(px_w, px_h)?;
    frame.SetPixelFormat(&mut fmt)?;
    frame.WriteSource(&bitmap, std::ptr::null())?;
    frame.Commit()?;
    encoder.Commit()?;

    Ok(())
}
