# Architecture & Workspace Overview

`twinkle-tray-rs` is a native Windows display controller structured as a 7-crate Cargo workspace. The architecture isolates potentially unstable Win32/DDC-CI display driver calls in a dedicated worker process (`tt-monitor.exe`) while keeping the tray UI (`twinkle-tray-rs.exe`) responsive, low-memory, and resilient to driver hangs.

## Workspace Crates

| Crate | Binary / Library | Responsibility |
| --- | --- | --- |
| `crates/tt-core` | Library (`tt-core`) | Shared data types (`MonitorInfo`, `AppSettings`, `WorkerConfig`), brightness/remap/calibration/extended-minimum math, JSON-line worker protocol (`Request`, `Response`, `Event`, `WorkerMessage`), VCP allowlist, transactional atomic file saver (`TransactionalFileSaver`), storage path resolution (`StoragePaths`), debounced background `SettingsWriter`, rotating logger (`RotatingLogger`), and DDC/CI crash sentinel & quarantine (`DdcSentinel`, `DdcQuarantine`). |
| `crates/tt-i18n` | Library (`tt-i18n`) | Embeds all 38 locale JSON files via `include_str!`, parsing only the active locale and `"en"` fallback at runtime. Resolves Windows language preferences (including Chinese script mapping), formats placeholders, and detects RTL locales. |
| `crates/tt-automation` | Library (`tt-automation`) | Pure-Rust `SunCalc` solar ephemeris, deterministic time-of-day scheduler (`TimeScheduler`) with smooth transitions and continuous LERP, Windows COM ambient light sensor (`ISensorManager`) + `FakeLightSensor` + deduplicating background `LightSensorWorker`, automation priority arbitration, and Win32 power/sleep/lid/idle event decoding. |
| `crates/tt-platform` | Library (`tt-platform`) | Win32 platform integrations: CLI argument parser (`parse_args`), single-instance mutex + `WM_COPYDATA` forwarding, hardened overlapped named pipe server (`NamedPipeServer`), loopback UDP command server (`UdpCommandServer`), global hotkey parsing/registration (`RegisterHotKey`), Windows startup registry (`HKCU\...\Run`), and window helpers. |
| `crates/tt-updater` | Library (`tt-updater`) | GitHub Releases update checker and downloader using WinHTTP, `update.json` manifest parsing, SHA-256 verification, optional `SHA256SUMS` + Ed25519 signature metadata handling, and persistent `update-state.json` tracking. |
| `crates/tt-monitor` | Binary (`tt-monitor.exe`) | Isolated display control worker and standalone `--probe` diagnostic tool. Implements Windows DDC/CI, WMI/IOCTL laptop backlight, HDR SDR white-level, and GDI gamma ramp backends, plus a deterministic `MockBackend`. |
| `crates/tt-app` | Binary (`twinkle-tray-rs.exe`) | Native Win32 + Direct2D/DirectWrite GUI, system tray icon and context menu, low-level taskbar mouse-wheel hook, AccessKit UI Automation integration, Settings window, OSD overlays, First-Run Intro window, and headless PNG preview renderer. |

## Multi-Process Worker Architecture (`tt-app` ↔ `tt-monitor`)

To prevent buggy GPU or monitor DDC/CI drivers from freezing or crashing the system tray UI, all hardware display I/O runs out-of-process in `tt-monitor.exe`.

### Transport & Message Protocol

`tt-app` spawns `tt-monitor.exe --worker` (or `--mock` in mock mode) with `CREATE_NO_WINDOW` and communicates over newline-delimited JSON (`encode_json_line` / `decode_json_line`) on `stdin`/`stdout`:

- **`tt-app` → `tt-monitor` (`Request`)**:
  - `ping`, `apply_worker_config`, `clear_quarantine`, `enumerate` (`include_capabilities`), `refresh_all`, `shutdown`
  - Per-monitor commands: `set_brightness`, `set_contrast`, `set_volume`, `set_mute`, `set_input`, `set_power`, `set_sdr_white_level`, `set_gamma_brightness`, `set_vcp_feature`, `get_vcp_feature`
- **`tt-monitor` → `tt-app` (`WorkerMessage`)**:
  - `Response`: `ready`, `pong`, `monitors`, `brightness_updated`, `feature_updated`, `inputs_discovered`, `error`
  - `Event`: `display_changed`, `monitor_updated`, `worker_warning`
- **`stderr` capture**: `tt-app` reads `tt-monitor`'s `stderr` on a dedicated `tt-ipc-err` thread, writing lines to the rotating log file and retaining a 64-line ring buffer for diagnostic reports.

### Coalescing & Non-Blocking Dispatch

- **Client Outbox (`tt-app/src/ipc.rs`)**:
  - Discrete commands (`apply_worker_config`, `enumerate`, `refresh_all`, `set_mute`, `set_input`, `set_power`, `shutdown`) are queued in order without dropping (duplicate queued `apply_worker_config` snapshots coalesce in place; duplicate `refresh_all` requests are deduplicated).
  - Continuous slider updates (`set_brightness`, `set_contrast`, `set_volume`, `set_sdr_white_level`, `set_gamma_brightness`) coalesce to the latest value per `(monitor_id, slider_kind)` and allow at most one in-flight continuous write per monitor (with a `1500 ms` safety timeout) so a slow DDC/CI monitor never head-of-line blocks faster monitors.
- **Worker Mailboxes (`tt-monitor/src/main.rs`)**:
  - Enumeration (`enumerate`, `refresh_all`) runs on a dedicated `tt-enum-worker` thread.
  - Each monitor ID gets its own `tt-mon-<id>` worker thread with a `MonitorMailbox` that prioritizes discrete commands and coalesces continuous slider updates.
- **Non-Blocking Shutdown**: Retiring `IpcClient` instances are handed to a background `WorkerReaper` (`tt-ipc-reaper` thread) so waiting for child exit never stalls the Win32 message loop.

### Crash Isolation, Backoff & Quarantine

- **Automatic Restart Backoff**: If `tt-monitor.exe` exits unexpectedly, `IpcClient` restarts it with bounded exponential backoff: up to `3` consecutive retries within a `60 s` window (`1 s`, `2 s`, `4 s`). If exhausted, the worker transitions to `Disconnected` until a manual Refresh, `WM_DISPLAYCHANGE`, or `WM_POWERBROADCAST` triggers `restart_if_disconnected()`.
- **Crash Sentinel (`ddc-unstable.json`)**: Before risky DDC/CI driver calls, `DdcSentinel` writes an active JSON marker containing `monitor_id`, `operation`, and `timestamp_epoch_ms`, removing it on normal completion (via RAII `SentinelGuard`).
- **Persistent Quarantine (`ddc-quarantine.json`)**: On startup, if `tt-monitor` finds an active `ddc-unstable.json`, it records the offending `monitor_id` in `ddc-quarantine.json`, clears the sentinel, emits `Event::WorkerWarning`, and skips DDC/CI calls for that monitor until the user clicks **Re-enable display control** (`Request::ClearQuarantine`).

## Storage & Durability

- **Atomic Writes (`TransactionalFileSaver`)**: All JSON writes go to a unique sibling temp file (`.<filename>.<pid>.<nanos>.<seq>.tmp`), call `flush()` and `sync_all()`, and atomically rename into place with Windows rename retry backoff (`20`, `40`, `80`, `120`, `200 ms`).
- **Debounced Settings Persistence (`SettingsWriter`)**: UI changes enqueue `AppSettings` snapshots to a background `tt-settings-writer` thread that coalesces rapid edits and flushes immediately on shutdown.
- **Corrupt Settings Quarantine**: `load_settings_checked` detects malformed `settings.json`, copies it to a timestamped sibling backup (`settings.json.corrupt.<YYYYMMDD-HHMMSS>.bak`), loads defaults, and displays a dismissible warning banner. If reading or backing up fails, auto-save is paused (`should_block_overwrite()`) to avoid overwriting user data.

## Rendering & UI Pipeline

- **Win32 + Direct2D / DirectWrite (`tt-app/src/renderer.rs`, `app.rs`, `theme.rs`)**:
  - Four native Win32 windows: Brightness Panel (`TwinkleTrayRs.Panel`), Settings, OSD Overlay, and First-Run Intro.
  - Defaults to software Direct2D (`D2D1_RENDER_TARGET_TYPE_SOFTWARE`) when `hardware_rendering` is `false` to keep GPU/VRAM usage minimal. When `hardware_rendering` is `true`, tries `D2D1_RENDER_TARGET_TYPE_DEFAULT` and automatically falls back to `D2D1_RENDER_TARGET_TYPE_SOFTWARE`.
  - Caches device-dependent brushes (`BrushCache`) per render target and clears them strictly before releasing the render target.
  - Applies Windows 11 DWM attributes (`DWMWA_USE_IMMERSIVE_DARK_MODE`, `DWMWA_WINDOW_CORNER_PREFERENCE`, `DWMWA_SYSTEMBACKDROP_TYPE` for Mica/Acrylic/Solid, and `DwmExtendFrameIntoClientArea`).
- **Deferred Action Pattern**: Win32 window procedures enqueue `DeferredAction` items and execute them only after dropping `RefMut<AppState>`, preventing synchronous `WndProc` re-entrancy panics.
- **Isolated Taskbar Scroll Hook**: Taskbar wheel scrolling runs on a dedicated `MouseHookThread` with cached taskbar geometry (`TASKBAR_RECT_CACHE`) so mouse events never block on UI locks.
- **Memory Telemetry**: The **About & Memory** tab queries `K32GetProcessMemoryInfo` for both `twinkle-tray-rs.exe` and `tt-monitor.exe` only while that tab is actively visible (`should_arm_memory_timer`).

## Release & Auto-Update Pipeline

- **CI & Releases**: `.github/workflows/ci.yml` enforces `cargo fmt`, `cargo clippy -- -D warnings`, and `cargo test` on `windows-latest`. `.github/workflows/release.yml` builds UTC+8 CalVer releases (`<yyyy>.<MMdd>.<HHmmss>`), packages the Inno Setup installer (`installer/twinkle-tray-rs.iss`) and portable zip, and runs `scripts/generate_update_manifest.py` to emit `update.json`, `SHA256SUMS`, and optional `SHA256SUMS.sig`.
- **In-App Updater (`tt-updater`)**: Fetches `https://github.com/ID-VerNe/twinkle-tray-rs/releases/latest/download/update.json` over WinHTTP, compares versions, downloads the selected asset to `updates\`, verifies SHA-256 checksum and file size, and tracks state in `update-state.json`.
