#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod a11y_tree;
mod app;
mod ipc;
mod memory;
mod preview;
mod renderer;
mod theme;
mod tray;

use std::path::PathBuf;

use tt_core::ThemeMode;
use tt_platform::cli::parse_args;
use tt_platform::single_instance::{find_window_and_forward, SingleInstanceGuard};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

use crate::renderer::SettingsTab;

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let parsed = parse_args(&raw_args);

    let theme_override: Option<ThemeMode> = parsed.theme;

    // Standalone preview rendering flags (never touch single-instance mutex)
    if let Some(out_path) = parsed.render_preview.as_deref() {
        let path = PathBuf::from(out_path);
        let result = if let Some(tab_name) = parsed.preview_tab.as_deref() {
            let tab = parse_settings_tab(tab_name);
            preview::render_settings_preview(&path, theme_override, tab)
        } else if raw_args
            .iter()
            .any(|a| a.eq_ignore_ascii_case("--preview-overlay"))
        {
            let classic = raw_args.iter().any(|a| a.eq_ignore_ascii_case("--classic"));
            preview::render_overlay_preview(&path, theme_override, classic)
        } else {
            preview::render_panel_preview(&path, theme_override, parsed.expand_contrast)
        };
        if let Err(err) = result {
            eprintln!("preview render failed: {err}");
            std::process::exit(1);
        }
        return;
    }

    // Quick --list output (standalone probe via tt-monitor if present)
    if parsed.list {
        print_monitors_list();
        return;
    }

    // Single-instance guard + CLI forwarding to already-running instance
    let _guard = match SingleInstanceGuard::try_acquire_default() {
        Ok(guard) if guard.is_primary() => Some(guard),
        Ok(_) => {
            if parsed.is_action_command() || parsed.settings || parsed.show_on_start || parsed.panel
            {
                let _ = find_window_and_forward("TwinkleTrayRs.Panel", &parsed);
            }
            return;
        }
        Err(_) => None,
    };

    let udp_mode = raw_args.iter().any(|a| a.eq_ignore_ascii_case("--udp"));
    let opts = app::LaunchOptions {
        show_on_start: parsed.show_on_start || parsed.panel,
        open_settings: parsed.settings,
        open_intro: parsed.intro,
        mock_mode: parsed.mock,
        udp_mode,
        theme_override,
        initial_cli: if parsed.is_action_command() {
            Some(parsed)
        } else {
            None
        },
    };

    if let Err(err) = app::run_gui(opts) {
        eprintln!("twinkle-tray-rs error: {err}");
        std::process::exit(1);
    }
}

fn parse_settings_tab(name: &str) -> SettingsTab {
    match name.trim().to_ascii_lowercase().as_str() {
        "monitors" | "monitor" => SettingsTab::Monitors,
        "features" | "feature" => SettingsTab::Features,
        "time" | "timeadjustments" | "time-adjustments" | "schedule" => {
            SettingsTab::TimeAdjustments
        }
        "hotkeys" | "hotkey" => SettingsTab::Hotkeys,
        "sensor" | "lightsensor" | "light-sensor" => SettingsTab::LightSensor,
        "about" | "memory" => SettingsTab::About,
        _ => SettingsTab::General,
    }
}

fn print_monitors_list() {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let worker = dir.join("tt-monitor.exe");
            if worker.exists() {
                let _ = std::process::Command::new(worker).arg("--probe").status();
                return;
            }
        }
    }
    let mocks = tt_core::MonitorInfo::mock_monitors();
    for (i, m) in mocks.iter().enumerate() {
        println!(
            "[{}] {} ({:?}) {}%",
            i + 1,
            m.name,
            m.monitor_type,
            m.brightness
        );
    }
}
