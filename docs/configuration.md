# Configuration & Settings Reference

Twinkle Tray RS stores its configuration as human-readable JSON in `settings.json` and writes updates atomically using `TransactionalFileSaver` via a debounced background writer (`SettingsWriter`).

## Storage Locations

`StoragePaths::default_paths()` resolves the data directory in the following priority order:

1. **Portable Mode**: If a file or directory named `portable` exists in the same folder as `twinkle-tray-rs.exe`, all data is stored in:
   ```text
   <exe_dir>\data\
   ```
2. **Standard Installed Mode (Windows)**:
   ```text
   %LOCALAPPDATA%\TwinkleTrayRs\
   ```
3. **Fallbacks** (if `LOCALAPPDATA` is unset): `%APPDATA%\TwinkleTrayRs\`, then `%TEMP%\TwinkleTrayRs\`.

### Files & Subdirectories

| Path (relative to data dir) | Purpose |
| --- | --- |
| `settings.json` | Main application settings (`AppSettings`). Can be opened from **Settings → General → Open Settings File**. |
| `settings.json.corrupt.<YYYYMMDD-HHMMSS>.bak` | Automatic timestamped backup created if `settings.json` contains malformed JSON on startup. |
| `known-displays.json` | Reserved path for known display metadata. |
| `update-state.json` | Updater state (`last_check_epoch_ms`, `skipped_version`, `downloaded_version`, `downloaded_path`). |
| `ddc-unstable.json` | Active crash-isolation sentinel written during risky DDC/CI driver calls and removed on completion. |
| `ddc-quarantine.json` | Persistent list of monitor IDs quarantined after a DDC/CI driver crash/hang. |
| `logs\twinkle-tray-rs.log` | Primary rotating log file (`2 MiB` max size). |
| `logs\twinkle-tray-rs.log.1` | Single rotated log backup. |
| `logs\diagnostic-report-<epoch>.txt` | Diagnostic reports generated via **Settings → General → Generate Report**. |
| `updates\` | Staging directory for downloaded release archives. |

## Corrupt Settings Recovery

On startup, `load_settings_checked()` validates `settings.json`:

- **Missing file**: First-run defaults are loaded cleanly (`DefaultFirstRun`).
- **Malformed JSON**: The original file is copied verbatim to a timestamped sibling backup (`settings.json.corrupt.<YYYYMMDD-HHMMSS>.bak`, with an optional counter suffix if multiple backups occur in the same second), defaults are loaded, and a dismissible warning banner is shown in Settings.
- **Unreadable file or backup failure** (e.g., read-only directory): Defaults are loaded in memory and automatic saving is paused (`should_block_overwrite() == true`) so your existing `settings.json` is never silently overwritten.

## Windows Autolaunch

Enabling **Launch at Windows startup** (`auto_launch: true` or the Inno Setup installer task) writes a `REG_SZ` entry to:

- **Registry Key**: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`
- **Value Name**: `Twinkle Tray RS`
- **Value Data**: `"<path-to-twinkle-tray-rs.exe>"`

Disabling the toggle removes this registry value.

## `settings.json` Schema Reference

All fields use `#[serde(default)]`, so omitted fields automatically fall back to their defaults.

### General, Appearance & Behavior

| Key | Type | Default | Valid Values / Notes |
| --- | --- | --- | --- |
| `theme` | string | `"system"` | `"system"`, `"dark"`, `"light"` |
| `backdrop` | string | `"mica"` | `"mica"`, `"acrylic"`, `"solid"` (Windows 11 DWM backdrop) |
| `language` | string | `"system"` | `"system"` or any of the 38 bundled locale codes (see [Accessibility & Localization](accessibility-and-localization.md)) |
| `intro_shown` | bool | `false` | Tracks whether the First-Run Intro window has been shown |
| `auto_launch` | bool | `false` | Launch at Windows sign-in (`HKCU\...\Run`) |
| `compact_panel` | bool | `false` | Compact vertical spacing in the brightness panel |
| `linked_levels` | bool | `false` | Move all visible displays together when adjusting brightness |
| `panel_width` | u32 | `356` | Brightness panel width in DIPs |
| `use_acrylic` | bool | `false` | Legacy acrylic toggle (superseded by `backdrop`) |
| `hardware_rendering` | bool | `false` | `false` = software Direct2D (lowest VRAM/RAM); `true` = hardware Direct2D with automatic software fallback |
| `show_percentage` | bool | `true` | Display numeric percentage labels next to sliders |
| `hide_closed_lid` | bool | `false` | Hide built-in laptop displays while the lid is closed |
| `poll_interval_ms` | u64 | `500` | Background polling interval in milliseconds |
| `overlay_timeout_ms` | u64 | `3000` | OSD auto-hide timeout in milliseconds (UI range `500..=10000`) |
| `overlay_style` | string | `"win11"` | `"win11"` or `"classic"` (vertical columns) |
| `scroll_amount` | u8 | `2` | Percentage step for taskbar mouse-wheel scroll and keyboard arrow slider steps |
| `hotkey_percent` | u8 | `10` | Percentage step for `brightness_up` and `brightness_down` hotkeys |
| `use_mock_monitors` | bool | `false` | Use built-in deterministic mock monitors instead of hardware |
| `tray_icon_style` | string | `"sun"` | `"sun"` (adaptive sun icon) or `"percent"` (live numeric icon) |
| `override_taskbar_position` | string \| null | `null` | Optional taskbar edge override (`"bottom"`, `"top"`, `"left"`, `"right"`, or `null` for auto-detect) |
| `override_taskbar_gap` | i32 \| null | `null` | Optional pixel gap between taskbar and panel |
| `sleep_action` | string | `"ps"` | `"ps"` (Windows `SC_MONITORPOWER` display off) or `"ddc"` (DDC/CI VCP `0xD6` standby) |
| `ddc_power_off_value` | u8 | `5` | MCCS VCP `0xD6` value used for DDC power-off (clamped to `2..=5`; `0` defaults to `5`) |

### Extra DDC/CI Features

| Key | Type | Default | Notes |
| --- | --- | --- | --- |
| `enable_contrast` | bool | `true` | Show Contrast (`0x12`) control for supported monitors |
| `enable_volume` | bool | `true` | Show Volume (`0x62`) and Mute (`0x8D`) controls for supported monitors |
| `enable_input_switch` | bool | `true` | Show Input Source (`0x60`) buttons for supported monitors |
| `enable_power` | bool | `true` | Show per-monitor Power (`0xD6`) button for supported monitors |

### Per-Monitor Overrides, Ordering & Visibility

Monitor keys match `MonitorInfo.key` (or `MonitorInfo.id` as fallback; `remaps` and `calibration_points` also fall back to `MonitorInfo.name`).

| Key | Type | Default | Notes |
| --- | --- | --- | --- |
| `hidden_displays` | `string[]` | `[]` | Monitor keys/IDs hidden from the brightness panel |
| `disabled_ddc_displays` | `string[]` | `[]` | Monitor keys/IDs excluded from DDC/CI communication |
| `custom_names` | `map<string, string>` | `{}` | Custom display names keyed by monitor key |
| `display_order` | `string[]` | `[]` | Ordered list of monitor keys; disconnected monitors retain their relative slots |
| `remaps` | `map<string, [u8, u8]>` | `{}` | Per-monitor `(min, max)` hardware brightness range (`0..=100`) |
| `calibration_points` | `map<string, [f64, f64][]>` | `{}` | Per-monitor piecewise-linear calibration control points `[[ui, hw], ...]` |
| `sdr_as_main_slider` | `string[]` | `[]` | HDR monitor keys/IDs where the main slider controls Windows SDR white level (`80–480 nits`) |
| `gamma_as_main_slider` | `string[]` | `[]` | Monitor keys/IDs using software GDI gamma (`20–100%`) as the main slider |
| `extend_minimum_displays` | `string[]` | `[]` | Monitor keys/IDs combining hardware brightness with software gamma below the breakpoint |
| `extend_minimum_breakpoints` | `map<string, u8>` | `{}` | Per-monitor extended-minimum breakpoint (`1..=90`, default `20`) |
| `user_vcp_overrides` | `map<string, u8>` | `{}` | Per-monitor VCP brightness code override (e.g., `16`=`0x10`, `19`=`0x13`, `107`=`0x6B`, `18`=`0x12`) |

### IPC, UDP & Security

| Key | Type | Default | Notes |
| --- | --- | --- | --- |
| `udp_enabled` | bool | `false` | Enable loopback UDP command server on startup |
| `udp_port` | u16 | `14715` | Localhost UDP port (`127.0.0.1:<udp_port>`) |
| `udp_auth_token` | string \| null | `null` | Optional shared secret for UDP commands (max 512 bytes; redacted in diagnostic reports) |
| `allow_arbitrary_vcp` | bool | `false` | Allow `--vcp` writes outside `DEFAULT_ALLOWED_VCP_CODES` (`0x10`, `0x12`, `0x60`, `0x62`, `0x8D`) |

### Time-of-Day / Solar Scheduling & Automation

| Key | Type | Default | Valid Values / Notes |
| --- | --- | --- | --- |
| `check_time_at_startup` | bool | `true` | Apply active schedule rule immediately on app startup |
| `check_time_at_startup_after_sleep` | bool | `false` | Re-apply schedule rule after waking from sleep |
| `adjustment_time_speed` | string | `"medium"` | `"instant"`, `"slow"` (1%/500ms), `"medium"` (1%/100ms), `"fast"` (2%/40ms), `"veryFast"` (5%/15ms; also accepts `"very_fast"`) |
| `adjustment_time_animate` | bool | `false` | Continuously interpolate (LERP) brightness between consecutive rules |
| `wake_catchup_window_minutes` | u32 | `120` | Maximum sleep-catchup window in minutes (`0` = unlimited) |
| `automation_priority` | string | `"light_sensor_with_schedule_fallback"` | `"light_sensor_with_schedule_fallback"`, `"schedule_overrides_light_sensor"`, or `"schedule_caps_light_sensor"` |
| `suncalc_lat` | f64 | `0.0` | Latitude in degrees for `SunCalc` solar event calculations |
| `suncalc_lon` | f64 | `0.0` | Longitude in degrees for `SunCalc` solar event calculations |
| `adjustment_times` | `AdjustmentTimeRule[]` | `[]` | List of scheduled rules (see below) |
| `light_sensor` | `LightSensorConfig` | *(see below)* | Ambient light sensor settings |

#### `AdjustmentTimeRule` Object

| Field | Type | Default | Notes |
| --- | --- | --- | --- |
| `time` | string | `"08:00"` | Fixed local time in `"HH:MM"` format (used when `sun_event` is `null`) |
| `brightness` | u8 | `80` | Target brightness (`0..=100`) |
| `individual_monitors` | `map<string, u8>` | `{}` | Optional per-monitor brightness overrides |
| `enabled` | bool | `true` | Whether this rule is active |
| `sun_event` | string \| null | `null` | Optional `SunCalc` event name: `"solarNoon"`, `"nadir"`, `"sunrise"`, `"sunset"`, `"sunriseEnd"`, `"sunsetStart"`, `"dawn"`, `"dusk"`, `"nauticalDawn"`, `"nauticalDusk"`, `"nightEnd"`, `"night"`, `"goldenHourEnd"`, `"goldenHour"` (UI cycles `sunrise` → `sunset` → `goldenHour` → `dusk`) |
| `offset_minutes` | i32 | `0` | Minutes added to (or subtracted from) the resolved solar event |

#### `LightSensorConfig` Object

| Field | Type | Default | Notes |
| --- | --- | --- | --- |
| `enabled` | bool | `false` | Enable ambient light sensor polling |
| `source` | string | `"windows"` | `"windows"` (Windows COM `ISensorManager`) or `"fake"` (deterministic test sensor) |
| `polling_ms` | u64 | `2000` | Sensor polling interval in milliseconds |
| `min_lux` | f64 | `0.0` | Lower lux bound |
| `max_lux` | f64 | `1000.0` | Upper lux bound |
| `min_brightness` | u8 | `10` | Minimum output brightness (`0..=100`) |
| `max_brightness` | u8 | `100` | Maximum output brightness (`0..=100`) |
| `curve` | `[f64, u8][]` | `[[0.0,10],[50.0,35],[200.0,65],[500.0,85],[1000.0,100]]` | Piecewise-linear `(lux, brightness)` mapping points |

### Hotkeys

| Key | Type | Default | Notes |
| --- | --- | --- | --- |
| `hotkeys_break_linked_levels` | bool | `true` | Whether per-monitor hotkeys break linked brightness levels |
| `hotkeys` | `HotkeyBinding[]` | `[]` | List of global hotkey bindings (see below) |

#### `HotkeyBinding` Object

| Field | Type | Default | Notes |
| --- | --- | --- | --- |
| `id` | string | `""` | Unique binding identifier |
| `name` | string | `""` | Display label |
| `accelerator` | string | `""` | Electron/Win32-style accelerator (e.g., `"Ctrl+Alt+Up"`, `"Ctrl+Shift+F9"`, `"BrightnessUp"`). Modifiers: `Ctrl`/`Control`/`CommandOrControl`/`CmdOrCtrl`, `Alt`/`Option`, `Shift`, `Win`/`Windows`/`Super`/`Meta`/`Cmd`/`Command`, `AltGr`. |
| `action` | string | `""` | `"brightness_up"`, `"brightness_down"`, `"set_brightness"`, `"cycle_brightness"`, `"toggle_panel"`, or `"turn_off_displays"` |
| `enabled` | bool | `true` | Whether the hotkey is registered |
| `target_monitor` | string \| null | `null` | `null` = all monitors; `Some(key)` = specific monitor key |
| `brightness_value` | u8 | `50` | Target brightness (`0..=100`) for `"set_brightness"` |
| `cycle_presets` | `u8[]` | `[25, 50, 75, 100]` | Preset levels stepped through by `"cycle_brightness"` |
