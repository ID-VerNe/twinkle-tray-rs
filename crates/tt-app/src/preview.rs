use std::collections::HashSet;
use std::path::Path;

use tt_core::{AppSettings, MonitorInfo, ThemeMode};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppPBGRA,
    IWICImagingFactory, WICBitmapCacheOnDemand, WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::Foundation::GENERIC_WRITE;

use crate::ipc::WorkerStatus;
use crate::renderer::{
    draw_brightness_panel, PanelHit, PanelLayout, PanelRenderState, RenderResources,
    PANEL_WIDTH_DIP,
};
use crate::theme::{build_palette, is_windows_11, read_windows_accent_color, resolve_is_dark};

pub fn render_panel_preview(
    output_path: &Path,
    theme_override: Option<ThemeMode>,
    expand_contrast: bool,
) -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = render_inner(output_path, theme_override, expand_contrast);
        CoUninitialize();
        result
    }
}

unsafe fn render_inner(
    output_path: &Path,
    theme_override: Option<ThemeMode>,
    expand_contrast: bool,
) -> windows::core::Result<()> {
    let res = RenderResources::new()?;
    let wic: IWICImagingFactory =
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;

    let mut settings = AppSettings::default();
    if let Some(t) = theme_override {
        settings.theme = t;
    }
    let is_dark = resolve_is_dark(settings.theme);
    let is_win11 = is_windows_11();
    let accent = read_windows_accent_color();
    let palette = build_palette(is_dark, is_win11, accent);

    let monitors = MonitorInfo::mock_monitors();
    let mut expanded = HashSet::new();
    if expand_contrast {
        if let Some(first) = monitors.iter().find(|m| m.supports_contrast) {
            expanded.insert(first.id.clone());
        }
    }

    let layout = PanelLayout::compute(
        PANEL_WIDTH_DIP,
        &monitors,
        &expanded,
        settings.show_percentage,
    );

    let scale = 2.0f32;
    let dpi = 96.0 * scale;
    let px_w = (layout.width * scale).ceil() as u32;
    let px_h = (layout.height * scale).ceil() as u32;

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

    let rt = res.d2d_factory.CreateWicBitmapRenderTarget(&bitmap, &rt_props)?;
    rt.BeginDraw();

    let state = PanelRenderState {
        monitors: &monitors,
        settings: &settings,
        worker_status: WorkerStatus::Mock,
        expanded_contrast: &expanded,
        hovered: PanelHit::None,
        active_slider: None,
        backdrop_transparent: false,
        rounded_clip: true,
    };

    draw_brightness_panel(&rt, &res, &palette, &state, &layout);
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
