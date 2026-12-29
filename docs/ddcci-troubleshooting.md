# DDC/CI & Troubleshooting Guide

This guide explains how `tt-monitor.exe` controls displays on Windows, how crash isolation and quarantine protect your system, and how to diagnose displays that do not appear or fail to respond.

## Display Control Backends

`tt-monitor.exe` supports five control mechanisms depending on display type and user overrides:

1. **DDC/CI (`MonitorType::DdcCi`) — External Monitors**
   - Communicates over the display cable's I²C channel using Windows Monitor Configuration APIs (`GetVCPFeatureAndVCPFeatureReply`, `SetVCPFeature`, capabilities string parsing).
   - **Brightness VCP auto-detection**: Probes candidates in order `[0x10, 0x13, 0x6B, 0x12]` unless a per-monitor `user_vcp_overrides` code is configured.
   - **Standard MCCS VCP codes used**:
     - `0x10` — Luminance (Brightness)
     - `0x12` — Contrast (also used as brightness fallback on select displays)
     - `0x13` — Backlight Control (alternate brightness candidate)
     - `0x6B` — Backlight Level: White (alternate brightness candidate)
     - `0x60` — Input Source Select (labels parsed from capabilities string: `0x01` VGA-1, `0x02` VGA-2, `0x03` DVI-1, `0x04` DVI-2, `0x05`–`0x06` Composite, `0x07`–`0x08` S-Video, `0x09`–`0x0B` Tuner, `0x0C`–`0x0E` Component, `0x0F` DisplayPort-1, `0x10` DisplayPort-2, `0x11` HDMI-1, `0x12` HDMI-2, `0x1B` USB-C)
     - `0x62` — Audio Speaker Volume
     - `0x8D` — Audio Mute (`1` = muted, `2` = unmuted)
     - `0xD6` — Power Mode (`1` = On; off/standby uses `ddc_power_off_value`, clamped to `2..=5`, default `5`)
   - **Handle & Capability Caching**: `tt-monitor` caches static capabilities and open physical monitor handles per monitor ID and prunes stale entries when display topology changes.

2. **WMI / Video IOCTL (`MonitorType::Wmi`) — Built-In Laptop Panels**
   - Controls internal eDP/LVDS laptop displays via Windows `IOCTL_VIDEO_QUERY_SUPPORTED_BRIGHTNESS`, `IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS`, and `IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS` (and WMI brightness interfaces).
   - Respects `hide_closed_lid` via Windows `GUID_LIDSWITCH_STATE_CHANGE` power notifications.

3. **Windows HDR SDR White Level (`MonitorType::Hdr` / `sdr_as_main_slider`)**
   - Adjusts the Windows **SDR content brightness** slider on HDR-enabled displays via `DisplayConfigSetDeviceInfo` (`DISPLAYCONFIG_DEVICE_INFO_SET_SDR_WHITE_LEVEL`).
   - Maps `0..=100%` linearly to `80.0..=480.0 nits`.
   - Enable **HDR SDR** in **Settings → Monitors** when an HDR monitor locks its hardware DDC/CI luminance control.

4. **Software Gamma Fallback (`gamma_as_main_slider`)**
   - Adjusts display output in software using Win32 GDI `SetDeviceGammaRamp`.
   - Clamped to `20..=100%` (`SOFTWARE_BRIGHTNESS_MIN = 20`) to prevent accidentally blacking out the screen completely.
   - Useful for monitors or docks that block DDC/CI entirely.

5. **Extended Minimum Brightness (`extend_minimum_displays`)**
   - Splits the `0..=100%` UI slider across hardware brightness and software gamma around a configurable breakpoint (`extend_minimum_breakpoints`, `1..=90`, default `20`):
     - **At or above breakpoint**: Hardware brightness scales from `0%` to `100%`; software gamma stays at `100%`.
     - **Below breakpoint**: Hardware brightness stays at `0%`; software gamma scales smoothly from `20%` to `100%`.

## Crash Isolation & Quarantine

Some GPU drivers or monitor firmwares can hang or crash the calling process during DDC/CI I²C transactions. Twinkle Tray isolates this risk:

1. All DDC/CI calls run inside the separate `tt-monitor.exe` process.
2. Before risky DDC/CI calls, `tt-monitor` writes an active sentinel file (`ddc-unstable.json`) recording the `monitor_id`, `operation`, and `timestamp_epoch_ms`, then deletes it as soon as the call finishes.
3. If `tt-monitor.exe` crashes or is terminated mid-call, the next startup detects the leftover `ddc-unstable.json`, adds the offending monitor to `ddc-quarantine.json`, clears the sentinel, logs a warning, and notifies the UI.
4. Quarantined monitors are skipped during DDC/CI operations so the rest of your displays keep working. After updating GPU drivers or power-cycling the monitor, click **Re-enable display control** in the panel warning banner (which sends `Request::ClearQuarantine` and re-probes displays).

## Step-by-Step Troubleshooting

### 1. "No compatible displays found"

- **Enable DDC/CI in the monitor's physical OSD menu**: Open the on-screen menu using the monitor's buttons/joystick and look under **System**, **Others**, **Setup**, **Display**, or **Advanced** for **DDC/CI** → **On**.
- **Check picture modes**: Some monitors disable DDC/CI when *HDR*, *sRGB*, *Game*, *ECO*, or *Power Saving* presets are active. Test with a Standard/Custom preset.
- **Bypass hubs, docks, and adapters**: Connect the monitor directly with a DisplayPort or HDMI cable. Passive USB-C hubs, KVM switches, DisplayLink docks, and cheap HDMI/VGA/DVI adapters frequently block DDC/CI I²C lines.
- **Update GPU drivers**: Basic Microsoft Display Adapter drivers do not expose DDC/CI or WMI brightness. Install the latest WHQL driver from NVIDIA, AMD, or Intel and reboot.
- **Check hidden/disabled lists**: If the panel says all displays are hidden, open **Settings → Monitors** to unhide displays or re-enable DDC/CI.

### 2. Monitor stops responding after sleep or standby

- Unplug the monitor from AC power for 15–30 seconds, plug it back in, and click **Refresh** / **Retry** in Twinkle Tray.
- If the monitor uses a non-standard luminance VCP code, open **Settings → Monitors** and cycle the **VCP** override (`Auto` → `0x10` → `0x13` → `0x6B` → `0x12`).

### 3. Brightness changes on HDR monitors do nothing

- Most monitors lock hardware DDC/CI brightness while Windows HDR is enabled.
- Open **Settings → Monitors** and enable **HDR SDR** for that display so the main slider controls Windows' SDR content brightness (`80–480 nits`).

### 4. Monitor has no DDC/CI support at all

- Open **Settings → Monitors** and enable **Gamma** for software gamma dimming (`20%–100%`).

## Probing Displays & Generating Diagnostic Reports

### Running `tt-monitor --probe`

Run `tt-monitor.exe --probe` from PowerShell or Command Prompt to inspect raw hardware detection, VCP ranges, HDR state, and parsed input sources:

```powershell
& "$env:LOCALAPPDATA\Programs\TwinkleTrayRs\tt-monitor.exe" --probe
```

The command prints pretty-printed `MonitorInfo[]` JSON followed by a summary table showing connector, type, raw brightness range (`min..=max`), contrast, volume/mute, HDR status, input sources, and power support.

### Generating a Diagnostic Report

1. Open **Settings → General**.
2. Click **Generate Report**.
3. Twinkle Tray writes `diagnostic-report-<epoch>.txt` to your `logs\` folder (`%LOCALAPPDATA%\TwinkleTrayRs\logs\` or `<exe_dir>\data\logs\` in portable mode).

Each report contains:

- Timestamp (UTC), app version, worker status, and storage directory
- DDC/CI sentinel (`ddc-unstable.json`) and quarantine (`ddc-quarantine.json`) state
- Full `tt-monitor.exe --probe` `stdout` and `stderr`
- Recent worker `stderr` tail (up to 64 lines)
- Last 100 lines of `logs\twinkle-tray-rs.log`
- Redacted `settings.json` (`udp_auth_token` is automatically replaced with `"<redacted>"`)

Attach this file when opening an issue on [GitHub](https://github.com/ID-VerNe/twinkle-tray-rs/issues).
