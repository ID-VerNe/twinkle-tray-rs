# Twinkle Tray (`twinkle-tray-rs`)

A lightweight, native Windows display brightness controller written in Rust using Win32, Direct2D, and DirectWrite. Control external monitors over DDC/CI and laptop panels over WMI directly from the Windows system tray, global hotkeys, time-of-day/solar schedules, ambient light sensors, or the command line.

## Documentation

- [Architecture & Workspace Overview](docs/architecture.md) — Crate layout, `tt-monitor` worker isolation, storage durability, rendering pipeline, and auto-updater.
- [CLI, Named Pipe IPC & UDP Reference](docs/cli-and-ipc.md) — Command-line flags, single-instance forwarding, hardened named pipe IPC, loopback UDP authentication, and VCP allowlist.
- [Configuration & Settings Reference](docs/configuration.md) — Installed vs. portable storage paths, `settings.json` schema, corrupt-file recovery, and Windows autolaunch.
- [DDC/CI & Troubleshooting Guide](docs/ddcci-troubleshooting.md) — Display backends (DDC/CI, WMI, HDR SDR, Gamma, Extended Minimum), crash quarantine recovery, `tt-monitor --probe`, and diagnostic reports.
- [Accessibility & Localization Guide](docs/accessibility-and-localization.md) — Keyboard navigation, Windows UI Automation (AccessKit), High Contrast, DPI/text scaling, 38 bundled languages, and RTL mirroring.
- [Contributor & Agent Guidelines](AGENTS.md) — Pre-commit hooks and required local Cargo verification commands.

## Installation & Requirements

### System Requirements

- **OS**: Windows 10 or Windows 11 (x64).
- **Displays**: External monitors with DDC/CI enabled, built-in laptop panels supporting WMI brightness, Windows HDR displays (SDR white-level slider), or any display using software gamma fallback.

### Installer (Recommended)

1. Download the latest `twinkle-tray-rs-<version>-setup.exe` from the [GitHub Releases](https://github.com/ID-VerNe/twinkle-tray-rs/releases) page.
2. Run the per-user Inno Setup installer (no administrator privileges required; installs to `%LOCALAPPDATA%\Programs\TwinkleTrayRs`).
3. Optional installer tasks let you enable **Launch Twinkle Tray RS at Windows startup** and create a desktop shortcut.
4. When launched at the end of installation (`--first-run`), Twinkle Tray opens the first-run intro guide showing how to pin the tray icon to your taskbar.

### Portable Build

1. Download `twinkle-tray-rs-<version>-portable-x64.zip` from [GitHub Releases](https://github.com/ID-VerNe/twinkle-tray-rs/releases) and extract both `twinkle-tray-rs.exe` and `tt-monitor.exe` to a folder of your choice.
2. To store configuration, logs, and state alongside the executables instead of `%LOCALAPPDATA%\TwinkleTrayRs`, create an empty file or directory named `portable` in the same folder as `twinkle-tray-rs.exe`. Portable mode writes data to `<exe_dir>\data`.

## First-Run Onboarding & Pinning the Tray Icon

On a fresh start (when `intro_shown` is `false` and no CLI action/window flag is passed), Twinkle Tray displays a standalone **First-Run Intro** window explaining how to pin the tray icon and open the brightness panel. You can reopen it at any time from **Settings → About & Memory → Show Intro Guide** or by running `twinkle-tray-rs.exe --intro`.

By default, Windows places newly installed tray icons inside the hidden overflow menu (`^`) near the clock. Pinning Twinkle Tray makes adjusting brightness a single click:

### Windows 11

1. Click the **Show hidden icons** arrow (`^`) on the right side of the taskbar.
2. Drag the **Twinkle Tray sun icon** directly onto the taskbar next to the clock, **or**
3. Right-click the taskbar → **Taskbar settings** → **Other system tray icons** → toggle **Twinkle Tray** to **On**.

### Windows 10

1. Click the **Show hidden icons** arrow (`^`) on the right side of the taskbar.
2. Drag the **Twinkle Tray sun icon** onto the taskbar notification area, **or**
3. Open **Settings → Personalization → Taskbar → Select which icons appear on the taskbar** and turn on **Twinkle Tray**.

## Features

### Brightness Panel & OSD Modes

- **Native Tray Flyout**: Left-click the tray icon to open the brightness panel; right-click for quick actions (*Show/Hide Brightness Panel*, *Refresh Monitors*, *Turn Off Displays*, *Settings...*, *Quit Twinkle Tray*).
- **Per-Monitor & Linked Sliders**: Adjust displays independently or toggle **Linked Levels** to move all visible displays together. Supports compact panel mode, optional percentage readouts, and customizable panel width.
- **Additional DDC/CI Controls**: Expand any compatible monitor in the panel to adjust **Contrast** (`0x12`), **Volume** (`0x62`), **Mute** (`0x8D`), **Input Source** (`0x60`), **Power/Standby** (`0xD6`), or **HDR SDR White Level** (configurable under **Settings → Features**).
- **Taskbar Mouse-Wheel Control**: Scroll over the Windows taskbar to adjust brightness in steps of `scroll_amount` (default `2%`) via a dedicated low-level mouse hook thread.
- **Tray Icon Styles**: Choose between the adaptive `sun` icon or a live numeric `percent` icon (`tray_icon_style`) that matches light/dark taskbars.
- **On-Screen Display (OSD) Modes**: Displays a transient overlay during hotkey, taskbar scroll, or CLI (`--overlay`) adjustments. Switch between **Windows 11** (`win11`) and **Classic** (`classic`, vertical columns) styles and configure the auto-hide timeout (`500 ms`–`10000 ms`, default `3000 ms`).
- **Display Sleep Action**: Turn off displays from the panel footer, tray menu, or a hotkey using either Windows display power-off (`ps`, default) or DDC/CI standby (`ddc`, VCP `0xD6`).
- **Fluent Backdrops & Themes**: Supports **System**, **Dark**, and **Light** themes with Windows 11 **Mica**, **Acrylic**, or **Solid** backdrops and automatic Windows accent color adaptation.

### Monitor Overrides, Ordering & Visibility

Configure per-monitor behavior in **Settings → Monitors** (or in `settings.json`):

- **Custom Names & Reordering**: Rename displays with an accessible rename dialog and reorder them with Move Up/Down buttons. Saved order (`display_order`) preserves slots for temporarily disconnected monitors.
- **Visibility & DDC/CI Control**: Hide individual monitors from the brightness panel (`hidden_displays`), disable DDC/CI for specific monitors (`disabled_ddc_displays`), or automatically hide built-in laptop panels when the lid is closed (`hide_closed_lid`).
- **Brightness Remapping & Calibration**: Restrict hardware output to a custom `(min, max)` range (`remaps`) or define piecewise-linear calibration curves (`calibration_points`).
- **VCP Brightness Override**: Cycle non-standard luminance VCP codes per monitor (`Auto` → `0x10` → `0x13` → `0x6B` → `0x12`) when a monitor does not respond to standard VCP `0x10`.
- **HDR SDR White Level**: Route the main slider on HDR displays to the Windows SDR content brightness level (`80–480 nits`, `sdr_as_main_slider`).
- **Software Gamma Fallback & Extended Minimum**: Use GDI gamma ramps (`20%–100%`) as the main slider (`gamma_as_main_slider`) or combine hardware brightness with software gamma below a configurable breakpoint (`extend_minimum_displays`, default breakpoint `20%`) for deeper nighttime dimming.

### Time-of-Day / Solar Scheduling & Ambient Light Sensor

- **Time-of-Day & Solar (`SunCalc`) Schedules**: Create rules in **Settings → Time Adjustments** using fixed `HH:MM` times or solar events (`sunrise`, `sunset`, `goldenHour`, `dusk`, plus all 14 `SunCalc` events in `settings.json`) computed from your configured latitude and longitude (`suncalc_lat`, `suncalc_lon`) with optional minute offsets.
- **Smooth Transitions & Continuous LERP**: Choose transition speed (`instant`, `slow`, `medium`, `fast`, `veryFast`), enable continuous linear interpolation between consecutive rules (`adjustment_time_animate`), and configure startup/wake catch-up behavior (`check_time_at_startup`, `check_time_at_startup_after_sleep`, `wake_catchup_window_minutes`).
- **Ambient Light Sensor**: Integrate with built-in Windows ambient light sensors via COM (`ISensorManager`) or a deterministic `fake` sensor for testing, with configurable polling interval, lux bounds, brightness bounds, and piecewise-linear lux curves.
- **Automation Arbitration**: When both the ambient light sensor and time schedules are enabled, choose how they interact (`automation_priority`):
  - `light_sensor_with_schedule_fallback` (default)
  - `schedule_overrides_light_sensor`
  - `schedule_caps_light_sensor`

### Custom Hotkeys

Configure global Windows hotkeys in **Settings → Hotkeys**:

- **Inline Key Capture & Conflict Feedback**: Click a hotkey badge to capture any valid key combination (including `F1`–`F24`, media keys, and hardware `BrightnessUp`/`BrightnessDown` keys); press `Esc` to cancel capture. Registration conflicts with other apps are reported directly in the UI.
- **Supported Actions**:
  - `brightness_up` / `brightness_down` (steps by `hotkey_percent`, default `10%`)
  - `set_brightness` (jumps to a configured `0–100%` target)
  - `cycle_brightness` (steps through preset lists such as `25/50/75/100%`)
  - `toggle_panel` (shows or hides the brightness panel)
  - `turn_off_displays` (sleeps all displays or a targeted display)
- **Per-Monitor Targeting**: Target all displays or a specific monitor per binding. Optionally preserve or break linked brightness levels on hotkey presses (`hotkeys_break_linked_levels`).

### Accessibility, High Contrast, DPI/Text Scaling, RTL & Localization

- **Keyboard Navigation & Focus**: Full keyboard control across the Brightness Panel, Settings window, and First-Run Intro window (`Tab`/`Shift+Tab`, arrow keys, `Page Up`/`Page Down`, `Home`/`End`, `Enter`/`Space`, `Esc`) with visible focus rings.
- **Windows UI Automation (UIA)**: Powered by AccessKit (`a11y_tree.rs`), exposing window trees, sliders, switches, tabs, buttons, links, and polite live status regions to screen readers such as Narrator and NVDA.
- **WCAG 2.2 AA Contrast & High Contrast Mode**: Dynamically adjusts accent shades for readability and automatically switches to an opaque Windows system-color palette (`SPI_GETHIGHCONTRAST`) when High Contrast mode is active.
- **Per-Monitor V2 DPI & Text Scaling**: Crisp rendering across mixed-DPI multi-monitor setups and automatic scaling with Windows **Settings → Accessibility → Text size** (`TextScaleFactor`, `100%–225%`).
- **38 Bundled Languages & RTL Mirroring**: Automatically detects your Windows display language (with English fallback for missing keys) and mirrors layouts for right-to-left locales (`ar`, `ckb`, `fa`, `he`).

See [Accessibility & Localization Guide](docs/accessibility-and-localization.md) for full details and keyboard shortcut tables.

### GPU / Software Rendering Toggle

Twinkle Tray defaults to **software Direct2D rendering** (`hardware_rendering: false`) to keep idle RAM and GPU/VRAM footprint minimal. If you prefer GPU-accelerated rendering, toggle **Hardware rendering (GPU)** in **Settings → General**. If Direct2D hardware target creation fails on a system, Twinkle Tray automatically falls back to software rendering.

### Diagnostics & Log Export

- **One-Click Diagnostic Report**: Open **Settings → General → Generate Report** to write `diagnostic-report-<epoch>.txt` inside your `logs\` directory (`%LOCALAPPDATA%\TwinkleTrayRs\logs\` or `<exe_dir>\data\logs\` in portable mode).
- **Redacted & Complete**: Reports include app version, worker status, DDC/CI sentinel and quarantine state, live `tt-monitor --probe` output, recent worker `stderr`, the last 100 lines of `twinkle-tray-rs.log`, and your `settings.json` with `udp_auth_token` automatically redacted to `<redacted>`.
- **Rotating File Logs**: Runtime logs are written to `logs\twinkle-tray-rs.log` and automatically rotate at `2 MiB` with a single backup (`twinkle-tray-rs.log.1`).

## Enabling DDC/CI on Your Monitor

External monitors communicate brightness and other settings to Windows over **DDC/CI** (Display Data Channel / Command Interface). Many monitors ship with DDC/CI disabled or tucked inside their on-screen display (OSD) menu:

1. Press the physical menu button or joystick on your monitor to open its **OSD menu**.
2. Look under **System**, **Others**, **Setup**, **Display**, or **Advanced** for **DDC/CI**.
3. Set **DDC/CI** to **On / Enabled**.
4. Open the Twinkle Tray brightness panel and click **Retry** (or **Refresh**).

## DDC/CI Troubleshooting

If Twinkle Tray reports *"No compatible displays found"* or a monitor does not respond to brightness changes, work through the checklist below (see also the full [DDC/CI & Troubleshooting Guide](docs/ddcci-troubleshooting.md)):

1. **Enable DDC/CI in the monitor OSD**
   - Verify **DDC/CI** is switched **On** in your monitor's on-screen menu (see [Enabling DDC/CI on Your Monitor](#enabling-ddcci-on-your-monitor)).
   - Some monitors disable DDC/CI while certain picture presets (such as *sRGB*, *HDR*, *Game*, or *ECO/Power Saving* modes) are active. Try switching to a Standard or Custom preset to test.
2. **Check cables, adapters, and docks**
   - Direct **DisplayPort** and **HDMI** connections are the most reliable for DDC/CI.
   - Passive USB-C / Thunderbolt hubs, KVM switches, DisplayLink docks, and low-cost HDMI/VGA/DVI adapters frequently block or strip DDC/CI I²C signals. Test connecting the monitor directly to the GPU or laptop port.
3. **Update or reinstall GPU drivers**
   - Outdated or basic Microsoft Display Adapter drivers often do not expose DDC/CI or WMI brightness interfaces. Install the latest WHQL driver from NVIDIA, AMD, or Intel, then reboot.
4. **Power-cycle the monitor after sleep or standby**
   - Some monitor firmwares stop answering DDC/CI after waking from deep sleep. Unplug the monitor from AC power for 15–30 seconds, reconnect it, and click **Retry** in Twinkle Tray.
5. **Check HDR, Gamma, and per-monitor overrides**
   - For HDR displays where hardware DDC/CI is locked by the panel, open **Settings → Monitors** and enable **HDR SDR** (to control the Windows SDR content brightness slider) or **Gamma** (software fallback).
   - If a monitor uses a non-standard VCP code, cycle the VCP override in **Settings → Monitors** (`Auto` → `0x10` → `0x13` → `0x6B` → `0x12`).
   - If a monitor was automatically quarantined after a driver crash/hang, use the **Re-enable display control** button in the panel banner after updating drivers.
6. **Generate a diagnostic report**
   - Open **Settings → General → Generate Report** to save a redacted diagnostic summary (including `tt-monitor --probe` output and recent logs) that you can attach when filing an issue on [GitHub](https://github.com/ID-VerNe/twinkle-tray-rs/issues).

## CLI & IPC/UDP Overview

Flags are case-insensitive; value flags use `=` (for example, `--Set=60`, `--MonitorNum=1`):

```powershell
twinkle-tray-rs.exe --All --Set=60                      # Set all displays to 60%
twinkle-tray-rs.exe --MonitorNum=1 --Offset=+10         # Increase monitor 1 by 10%
twinkle-tray-rs.exe --MonitorID="Dell" --Set=50 --Overlay # Set matching monitor & show OSD
twinkle-tray-rs.exe --All --VCP=0x12:70                 # Set contrast (VCP 0x12) to 70
twinkle-tray-rs.exe --UseTime                           # Apply current time schedule rule
twinkle-tray-rs.exe --List                              # Probe monitors via tt-monitor --probe
twinkle-tray-rs.exe --Panel                             # Open the brightness panel
twinkle-tray-rs.exe --Settings                          # Open the Settings window
twinkle-tray-rs.exe --Intro                             # Open the first-run intro guide
```

Running instances also accept commands over:

- **Windows Named Pipe**: `\\.\pipe\twinkle-tray\cmds` (current-user DACL, local clients only).
- **Loopback UDP (optional)**: `127.0.0.1:14715` when launched with `--udp` or when `udp_enabled: true` in `settings.json`, with optional `udp_auth_token` authentication.
- **VCP Allowlist**: By default, IPC/CLI `--vcp` writes are restricted to `0x10`, `0x12`, `0x60`, `0x62`, and `0x8D` unless `allow_arbitrary_vcp: true` is set in `settings.json`.

See [CLI, Named Pipe IPC & UDP Reference](docs/cli-and-ipc.md) for the complete protocol specification.

## Building & Testing from Source

Requires the Rust stable toolchain on Windows (`x86_64-pc-windows-msvc`).

```powershell
# Build release binaries (twinkle-tray-rs.exe and tt-monitor.exe)
cargo build --release --workspace --locked

# Run CI verification checks
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

See [AGENTS.md](AGENTS.md) for `pre-commit` hook setup and contributor guidelines.

## License

Licensed under the MIT License (see `Cargo.toml`).
