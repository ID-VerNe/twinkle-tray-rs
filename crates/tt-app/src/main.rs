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
use tt_platform::cli::{format_help_text, parse_args_strict, serialize_command, CliArgs};
use tt_platform::pipe::{send_pipe_command, DEFAULT_PIPE_NAME};
use tt_platform::single_instance::{find_window_and_forward, SingleInstanceGuard};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

use crate::renderer::SettingsTab;

const APP_VERSION: &str = env!("TWINKLE_TRAY_VERSION");

fn attach_parent_console() {
    #[cfg(not(debug_assertions))]
    unsafe {
        use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn extract_ipc_error(reply: &str) -> Option<String> {
    let val: serde_json::Value = serde_json::from_str(reply.trim()).ok()?;
    val.get("error")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let parsed = match parse_args_strict(&raw_args) {
        Ok(args) => args,
        Err(err) => {
            attach_parent_console();
            eprintln!("Error: {err}");
            std::process::exit(1);
        }
    };

    if parsed.help {
        attach_parent_console();
        print!("{}", format_help_text());
        return;
    }

    if parsed.version {
        attach_parent_console();
        println!("twinkle-tray-rs {APP_VERSION}");
        return;
    }

    let theme_override: Option<ThemeMode> = parsed.theme;

    // Standalone preview rendering flags (never touch single-instance mutex)
    if let Some(out_path) = parsed.render_preview.as_deref() {
        let path = PathBuf::from(out_path);
        let result = if let Some(tab_name) = parsed.preview_tab.as_deref() {
            let tab = parse_settings_tab(tab_name);
            preview::render_settings_preview(&path, theme_override, tab)
        } else if parsed.preview_overlay {
            preview::render_overlay_preview(&path, theme_override, parsed.classic)
        } else {
            preview::render_panel_preview(&path, theme_override, parsed.expand_contrast)
        };
        if let Err(err) = result {
            attach_parent_console();
            eprintln!("preview render failed: {err}");
            std::process::exit(1);
        }
        return;
    }

    // Validate CLI action / target flag combinations before forwarding or running.
    if parsed.is_action_command() || parsed.has_monitor_target() {
        if let Err(err) = parsed.validate_command() {
            attach_parent_console();
            eprintln!("Error: {err}");
            std::process::exit(1);
        }
    }

    // --List: query running instance over named pipe first, else clean JSON probe.
    if parsed.list {
        attach_parent_console();
        if let Err(err) = print_monitors_list(parsed.mock) {
            eprintln!("Error: {err}");
            std::process::exit(1);
        }
        return;
    }

    // Single-instance guard + CLI forwarding to already-running instance
    let _guard = match SingleInstanceGuard::try_acquire_default() {
        Ok(guard) if guard.is_primary() => Some(guard),
        Ok(_) => {
            if !parsed.is_action_command() && !parsed.show_on_start && !parsed.intro {
                // Bare repeat launch: ask the running instance to open and focus the panel.
                let panel_cmd = CliArgs {
                    panel: true,
                    ..Default::default()
                };
                let sent_via_pipe = serialize_command(&panel_cmd)
                    .ok()
                    .and_then(|line| send_pipe_command(DEFAULT_PIPE_NAME, &line).ok())
                    .is_some();
                if !sent_via_pipe {
                    let _ = find_window_and_forward("TwinkleTrayRs.Panel", &panel_cmd);
                }
                return;
            }

            let pipe_result = serialize_command(&parsed)
                .and_then(|line| send_pipe_command(DEFAULT_PIPE_NAME, &line));
            match pipe_result {
                Ok(reply) => {
                    if let Some(err_msg) = extract_ipc_error(&reply) {
                        attach_parent_console();
                        eprintln!("Error: {err_msg}");
                        std::process::exit(1);
                    }
                    return;
                }
                Err(pipe_err) => {
                    let gui_only = !parsed.has_monitor_action()
                        && !parsed.turn_off_displays
                        && !parsed.use_time
                        && (parsed.panel || parsed.settings || parsed.show_on_start);
                    if gui_only {
                        let _ = find_window_and_forward("TwinkleTrayRs.Panel", &parsed);
                        return;
                    }
                    attach_parent_console();
                    eprintln!("Error: failed to send command to running instance: {pipe_err}");
                    std::process::exit(1);
                }
            }
        }
        Err(_) => None,
    };

    let opts = app::LaunchOptions {
        show_on_start: parsed.show_on_start || parsed.panel,
        open_settings: parsed.settings,
        open_intro: parsed.intro,
        mock_mode: parsed.mock,
        udp_mode: parsed.use_udp,
        theme_override,
        initial_cli: if parsed.is_action_command() {
            Some(parsed)
        } else {
            None
        },
    };

    if let Err(err) = app::run_gui(opts) {
        attach_parent_console();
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

fn print_monitors_list(mock: bool) -> Result<(), String> {
    if let Ok(reply) = send_pipe_command(DEFAULT_PIPE_NAME, "--List") {
        if let Some(err_msg) = extract_ipc_error(&reply) {
            return Err(err_msg);
        }
        println!("{reply}");
        return Ok(());
    }

    if mock {
        let json = serde_json::to_string_pretty(&tt_core::MonitorInfo::mock_monitors())
            .map_err(|e| format!("failed to serialize mock monitors: {e}"))?;
        println!("{json}");
        return Ok(());
    }

    let worker = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("tt-monitor.exe")))
        .filter(|path| path.exists())
        .ok_or_else(|| {
            "twinkle-tray-rs is not running and tt-monitor.exe was not found for fallback probing."
                .to_string()
        })?;

    let output = std::process::Command::new(&worker)
        .args(["--probe", "--json"])
        .output()
        .map_err(|e| format!("failed to run {}: {e}", worker.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!(
                "tt-monitor.exe --probe --json exited with {}",
                output.status
            )
        } else {
            stderr
        });
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    print!("{stdout}");
    if !stdout.ends_with('\n') {
        println!();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::extract_ipc_error;

    #[test]
    fn extract_ipc_error_detects_structured_error_payloads() {
        assert_eq!(extract_ipc_error("ok"), None);
        assert_eq!(extract_ipc_error("[]"), None);
        assert_eq!(
            extract_ipc_error(r#"{"error":"No matching monitor found."}"#),
            Some("No matching monitor found.".to_string())
        );
        assert_eq!(
            extract_ipc_error(r#"  {"error":"vcp code 0xFF is not allowed"}  "#),
            Some("vcp code 0xFF is not allowed".to_string())
        );
    }
}
