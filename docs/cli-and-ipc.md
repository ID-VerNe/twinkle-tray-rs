# CLI, Named Pipe IPC & UDP Reference

`twinkle-tray-rs` can be controlled from scripts, shortcuts, Stream Decks, or automation tools via its command-line interface, a local Windows named pipe, or an optional loopback UDP server.

## Command-Line Interface (`twinkle-tray-rs.exe`)

All flags are **case-insensitive**. Flags that accept a value use `=` syntax (for example, `--Set=50`, `--MonitorNum=1`), except `--theme`, `--render-preview`, and `--preview-tab` which accept either `--flag=value` or `--flag value`.

### Target Selection Flags

| Flag | Description |
| --- | --- |
| `--All` | Target all detected (non-disabled) monitors. |
| `--MonitorNum=<n>` | Target a 1-based monitor index in the current display order (e.g., `--MonitorNum=1`). |
| `--MonitorID=<substr>` | Target all monitors whose `id` or `name` contains `<substr>` (case-insensitive substring match; wrap in quotes if it contains spaces). |

### Brightness, VCP & Schedule Action Flags

| Flag | Description |
| --- | --- |
| `--Set=<n>` | Set target monitor(s) to brightness percentage `n` (rounded and clamped to `0..=100`). |
| `--Offset=<n>` | Adjust target monitor(s) by relative delta `n` (e.g., `--Offset=+10` or `--Offset=-15`), clamped to `0..=100`. |
| `--VCP=<code>:<value>` | Send a raw DDC/CI `SetVCPFeature` command to target monitor(s). Both `code` (`u8`) and `value` (`u16`) accept decimal or `0x`-prefixed hex (e.g., `--VCP=0x12:70` or `--VCP=18:70`). Subject to the [VCP Allowlist](#vcp-allowlist). |
| `--UseTime` | Force-evaluate and apply the currently active time-of-day / solar schedule rule immediately. |
| `--Overlay` | Show the OSD brightness overlay when applying a CLI brightness change. |

### Window, Query & Startup Flags

| Flag | Description |
| --- | --- |
| `--List` | Standalone mode: runs `tt-monitor.exe --probe` (if present beside `twinkle-tray-rs.exe`) and prints detected monitors as JSON plus a human-readable summary. Over IPC/UDP, returns the live monitor list as a JSON array. |
| `--Panel` | Open the brightness panel (also forwards to an already-running instance). |
| `--Show-On-Start` | Show the brightness panel on launch (also forwards to an already-running instance). |
| `--Settings` | Open the Settings window (also forwards to an already-running instance). |
| `--Intro` | Open the standalone First-Run Intro window on startup. |
| `--First-Run` | Passed by the Inno Setup installer post-install step; starts normally so first-run onboarding runs when `intro_shown` is `false`. |
| `--UDP` | Enable the loopback UDP command server for this session regardless of `settings.json`'s `udp_enabled` flag. |
| `--Mock` | Start with deterministic mock monitors instead of probing physical hardware. |
| `--Theme=<mode>` / `--Theme <mode>` | Override theme for this session (`system`, `dark`, or `light`). |

### Headless Preview Flags (Development / QA)

These flags render static PNG previews without acquiring the single-instance mutex:

| Flag | Description |
| --- | --- |
| `--Render-Preview=<path>` / `--Render-Preview <path>` | Render a PNG preview to `<path>` and exit. |
| `--Preview-Tab=<tab>` / `--Preview-Tab <tab>` | Render a specific Settings tab (`general`, `monitors`, `features`, `time`, `hotkeys`, `sensor`, `about`). |
| `--Preview-Overlay` | Render an OSD overlay preview instead of the panel (combine with `--Classic` for the Classic vertical-column OSD). |
| `--Expand-Contrast` | Expand per-monitor extra controls when rendering a panel preview. |

### CLI Examples

```powershell
# Set all displays to 60% brightness
twinkle-tray-rs.exe --All --Set=60

# Increase monitor 1 by 10% and show the OSD overlay
twinkle-tray-rs.exe --MonitorNum=1 --Offset=+10 --Overlay

# Decrease monitors matching "Dell" by 15%
twinkle-tray-rs.exe --MonitorID="Dell" --Offset=-15

# Set contrast (VCP 0x12) to 75 on monitor 1
twinkle-tray-rs.exe --MonitorNum=1 --VCP=0x12:75

# Apply the current time schedule rule immediately
twinkle-tray-rs.exe --UseTime

# Probe all monitors and print JSON + summary
twinkle-tray-rs.exe --List
```

## Standalone Monitor Probe (`tt-monitor.exe`)

`tt-monitor.exe` is normally spawned by `twinkle-tray-rs.exe`, but can also be invoked directly for diagnostics:

| Flag | Description |
| --- | --- |
| `--probe` | Enumerates all displays with full DDC/CI capabilities, prints pretty-printed `MonitorInfo[]` JSON followed by a summary table, and exits. |
| `--worker` | Default mode. Runs the stdio JSON-lines worker loop. |
| `--mock` | Uses the deterministic in-memory `MockBackend` (can be combined with `--probe` or `--worker`). |

```powershell
tt-monitor.exe --probe
tt-monitor.exe --probe --mock
```

## Single-Instance Forwarding

`twinkle-tray-rs.exe` enforces one primary instance per Windows session using the named mutex `Local\TwinkleTrayRs.SingleInstance`.

When a second instance is launched with an action or window flag (`--List` runs standalone; `--Panel`, `--Show-On-Start`, `--Settings`, `--Overlay`, `--UseTime`, `--Set=...`, `--Offset=...`, or `--VCP=...`), it locates the primary instance window (`TwinkleTrayRs.Panel`), serializes the parsed `CliArgs` as JSON, and forwards it via `WM_COPYDATA` (`dwData = 0x5454434C` / `"TTCL"`, `1500 ms` timeout) before exiting.

## Windows Named Pipe IPC

The primary instance automatically starts a hardened overlapped Windows named pipe server on:

```text
\\.\pipe\twinkle-tray\cmds
```

### Security & Limits

- **Current-User DACL**: Created with an explicit SDDL (`D:(A;;GA;;;{user_sid})`) granting access exclusively to the current Windows user SID.
- **Local Clients Only**: Created with `PIPE_REJECT_REMOTE_CLIENTS` and `FILE_FLAG_FIRST_PIPE_INSTANCE`.
- **Limits & Timeouts**: Maximum request size is `16 KiB` (`16384` bytes); read/write I/O timeout and UI reply timeout are each `2 seconds`.

### Accepted Request Formats

Each request is a single UTF-8 line terminated by `\n`:

1. **Raw CLI flags** (whitespace-separated, double quotes supported):
   ```text
   --All --Set=50
   --MonitorNum=1 --Offset=+10 --Overlay
   --List
   ```
2. **JSON-serialized `CliArgs`**:
   ```json
   {"all":true,"brightness":{"op":"set","value":50},"overlay":true}
   ```
   ```json
   {"monitor_num":1,"vcp":{"code":18,"value":70}}
   ```
3. **Legacy Twinkle Tray JSON envelopes**:
   ```json
   {"type":"list"}
   {"type":"panel"}
   {"type":"settings"}
   {"type":"overlay"}
   {"type":"usetime"}
   ```

### Responses

- `--List` / `{"type":"list"}`: Returns a compact JSON array of `MonitorInfo` objects.
- Successful action commands: Returns `ok`.
- Invalid command: Returns `{"error":"invalid command"}`.
- Disallowed VCP code: Returns `{"error":"vcp code 0xXX is not allowed"}`.
- UI dispatch timeout: Returns `{"error":"timeout"}`.

### PowerShell Named Pipe Example

```powershell
$pipe = [System.IO.Pipes.NamedPipeClientStream]::new('.', 'twinkle-tray\cmds', [System.IO.Pipes.PipeDirection]::InOut)
$pipe.Connect(2000)
$writer = [System.IO.StreamWriter]::new($pipe)
$reader = [System.IO.StreamReader]::new($pipe)
$writer.WriteLine('--List')
$writer.Flush()
$response = $reader.ReadLine()
$pipe.Dispose()
$response
```

## UDP Remote Control

UDP control is **disabled by default**. Enable it either:

- For a single session by launching `twinkle-tray-rs.exe --udp`, or
- Persistently by setting `"udp_enabled": true` in `settings.json`.

### Binding & Security

- **Default Endpoint**: `127.0.0.1:14715` (configurable port via `udp_port` in `settings.json`; defaults to `14715`).
- **Loopback-Only Enforcement**: The app binds strictly to `127.0.0.1:<udp_port>` (`allow_non_loopback = false`), rejecting non-loopback bind addresses.
- **Maximum Datagram Size**: `16 KiB` (`16384` bytes).

### Authentication (`udp_auth_token`)

You can require a shared secret by setting `"udp_auth_token": "your-secret-token"` in `settings.json` (up to `512` bytes; compared in constant time). The token is automatically redacted as `<redacted>` in diagnostic reports.

When `udp_auth_token` is configured (non-empty), every UDP datagram must authenticate using one of two formats:

1. **Text format** (`token=<secret> <command>`):
   ```text
   token=my-secret --All --Set=75
   token=my-secret --List
   ```
2. **JSON format** (`{"token":"<secret>", ...}`):
   ```json
   {"token":"my-secret","type":"list"}
   {"token":"my-secret","all":true,"brightness":{"op":"set","value":75}}
   ```

If authentication fails or the token is missing, the server replies with:

```json
{"error":"unauthorized"}
```

When `udp_auth_token` is `null` or empty, datagrams use the same text/JSON formats as the named pipe without a token prefix.

## VCP Allowlist

To prevent untrusted scripts from writing dangerous or firmware-resetting DDC/CI VCP codes, `--vcp` commands over CLI, Named Pipe, and UDP are checked against `DEFAULT_ALLOWED_VCP_CODES` when `allow_arbitrary_vcp` is `false` (the default):

| VCP Code | Hex | Feature |
| --- | --- | --- |
| `16` | `0x10` | Luminance (Brightness) |
| `18` | `0x12` | Contrast |
| `96` | `0x60` | Input Source |
| `98` | `0x62` | Audio Speaker Volume |
| `141` | `0x8D` | Audio Mute |

Requests targeting any other VCP code (such as `0xD6` power mode or factory-reset codes) are rejected over IPC/UDP with `{"error":"vcp code 0xXX is not allowed"}` and ignored on the CLI.

To permit arbitrary VCP codes, explicitly set `"allow_arbitrary_vcp": true` in `settings.json`.
