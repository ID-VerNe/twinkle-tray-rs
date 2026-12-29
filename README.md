# Twinkle Tray (`twinkle-tray-rs`)

A lightweight, native Windows display brightness controller written in Rust using Win32, Direct2D, and DirectWrite. Control external monitors over DDC/CI and laptop panels over WMI directly from the Windows system tray, global hotkeys, time schedules, ambient light sensors, or the command line.

## Features

- **Native Tray Panel & Settings**: Fast Win32 + Direct2D UI with Windows 11 Mica/Acrylic backdrops, High Contrast support, Per-Monitor V2 DPI scaling, keyboard navigation, and UI Automation (AccessKit) accessibility.
- **Broad Display Support**: DDC/CI brightness, contrast, volume, input source switching, and standby/power control for external monitors, plus WMI brightness for built-in laptop panels, HDR SDR white-level slider, and software gamma fallback.
- **Automation & Shortcuts**: Time-of-day and sunrise/sunset (`SunCalc`) schedules, Windows ambient light sensor support, customizable global hotkeys, and taskbar mouse-wheel brightness adjustment.
- **Command-Line & IPC**: Scriptable CLI (`--brightness`, `--all`, `--monitor`, `--vcp`, `--list`, `--panel`, `--settings`, `--intro`) backed by a local named pipe and optional UDP control.
- **Localized Interface**: Supports 40+ languages with automatic system language detection and right-to-left (RTL) layout mirroring.

## Installation

1. Download the latest Windows installer (`twinkle-tray-rs-setup.exe`) or portable zip from the [GitHub Releases](https://github.com/ID-VerNe/twinkle-tray-rs/releases) page.
2. Run the installer and follow the prompts. On first launch, Twinkle Tray displays a quick intro guide showing how to pin the tray icon to your taskbar.
3. For portable usage, extract the zip to any folder and place a `portable` marker (or run from the extracted folder) so settings are stored alongside the executable.

## Pinning the Tray Icon to the Taskbar

By default, Windows places newly installed tray icons inside the hidden overflow menu (`^`) near the clock. Pinning Twinkle Tray makes adjusting brightness a single click:

### Windows 11

1. Click the **Show hidden icons** arrow (`^`) on the right side of the taskbar.
2. Drag the **Twinkle Tray sun icon** directly onto the taskbar next to the clock, **or**
3. Right-click the taskbar → **Taskbar settings** → **Other system tray icons** → toggle **Twinkle Tray** to **On**.

### Windows 10

1. Click the **Show hidden icons** arrow (`^`) on the right side of the taskbar.
2. Drag the **Twinkle Tray sun icon** onto the taskbar notification area, **or**
3. Open **Settings → Personalization → Taskbar → Select which icons appear on the taskbar** and turn on **Twinkle Tray**.

You can reopen the built-in first-run intro guide at any time from **Settings → About & Memory → Show Intro Guide** (or by running `twinkle-tray-rs.exe --intro`).

## Enabling DDC/CI on Your Monitor

External monitors communicate brightness and other settings to Windows over **DDC/CI** (Display Data Channel / Command Interface). Many monitors ship with DDC/CI disabled or tucked inside their on-screen display (OSD) menu:

1. Press the physical menu button or joystick on your monitor to open its **OSD menu**.
2. Look under **System**, **Others**, **Setup**, **Display**, or **Advanced** for **DDC/CI**.
3. Set **DDC/CI** to **On / Enabled**.
4. Open the Twinkle Tray brightness panel and click **Retry** (or **Refresh**).

## DDC/CI Troubleshooting

If Twinkle Tray reports *"No compatible displays found"* or a monitor does not respond to brightness changes, work through the checklist below:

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
   - If a monitor uses a non-standard VCP code, cycle the VCP override in **Settings → Monitors**.
   - If a monitor was automatically quarantined after a driver hang, use the **Re-enable display control** button in the panel banner after updating drivers.
6. **Generate a diagnostic report**
   - Open **Settings → General → Generate Report** to save a redacted diagnostic summary (including `tt-monitor --probe` output and recent logs) that you can attach when filing an issue on [GitHub](https://github.com/ID-VerNe/twinkle-tray-rs/issues).

## Command-Line Usage

```text
twinkle-tray-rs.exe --all --set 60          # Set all displays to 60%
twinkle-tray-rs.exe --monitor 1 --offset +10 # Increase monitor 1 by 10%
twinkle-tray-rs.exe --list                  # Print detected monitors as JSON
twinkle-tray-rs.exe --panel                 # Open the brightness panel
twinkle-tray-rs.exe --settings              # Open the Settings window
twinkle-tray-rs.exe --intro                 # Open the first-run intro guide
```

## Building from Source

```powershell
cargo build --release --locked
cargo test --workspace --locked
```

## License

See [LICENSE](LICENSE) for details.
