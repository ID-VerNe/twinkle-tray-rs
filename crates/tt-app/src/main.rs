#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod ipc;
mod memory;
mod preview;
mod renderer;
mod theme;
mod tray;

use std::path::PathBuf;

use tt_core::ThemeMode;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut show_on_start = false;
    let mut mock_mode = false;
    let mut expand_contrast = false;
    let mut theme_override: Option<ThemeMode> = None;
    let mut render_preview_path: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--show-on-start" => show_on_start = true,
            "--mock" => mock_mode = true,
            "--expand-contrast" => expand_contrast = true,
            "--theme" => {
                if let Some(val) = args.get(i + 1) {
                    theme_override = match val.to_ascii_lowercase().as_str() {
                        "dark" => Some(ThemeMode::Dark),
                        "light" => Some(ThemeMode::Light),
                        "system" => Some(ThemeMode::System),
                        _ => None,
                    };
                    i += 1;
                }
            }
            "--render-preview" => {
                if let Some(path) = args.get(i + 1) {
                    render_preview_path = Some(PathBuf::from(path));
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }

    if let Some(out_path) = render_preview_path {
        if let Err(err) = preview::render_panel_preview(&out_path, theme_override, expand_contrast) {
            eprintln!("preview render failed: {err}");
            std::process::exit(1);
        }
        return;
    }

    let opts = app::LaunchOptions {
        show_on_start,
        mock_mode,
        theme_override,
    };

    if let Err(err) = app::run_gui(opts) {
        eprintln!("twinkle-tray-rs error: {err}");
        std::process::exit(1);
    }
}
