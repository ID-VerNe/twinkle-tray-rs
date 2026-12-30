use std::path::Path;

use serde_json::json;
use tt_core::ThemeMode;
use tt_platform::{
    apply_offset, build_launch_command, deserialize_command, format_accelerator, is_modifier_vk,
    is_tray_window_class, parse_accelerator, parse_args, parse_cycle_value, parse_pipe_line,
    parse_vcp_arg, point_in_rect, send_pipe_command, serialize_command, split_command_line,
    wheel_delta_to_brightness_step, BrightnessOp, HotkeyCombo, HotkeyCycleState, HotkeyParseError,
    NamedPipeServer, UdpCommandServer, VcpArg, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
    MOD_WIN, VK_BRIGHTNESS_DOWN, VK_BRIGHTNESS_UP,
};

#[test]
fn cli_parses_brightness_and_monitor_selectors() {
    let args = parse_args(["--MonitorNum=2", "--Set=75", "--Overlay"]);
    assert_eq!(args.monitor_num, Some(2));
    assert_eq!(args.brightness, Some(BrightnessOp::Set(75)));
    assert!(args.overlay);
    assert!(args.is_action_command());
    assert_eq!(args.validate_command(), Ok(()));

    let args = parse_args(["--MonitorID=\"UID2353\"", "--Offset=-15"]);
    assert_eq!(args.monitor_id.as_deref(), Some("UID2353"));
    assert_eq!(args.brightness, Some(BrightnessOp::Offset(-15)));
    assert_eq!(args.validate_command(), Ok(()));

    let args = parse_args(["--All", "--Set=50"]);
    assert!(args.all);
    assert_eq!(args.brightness, Some(BrightnessOp::Set(50)));
    assert_eq!(args.validate_command(), Ok(()));
}

#[test]
fn cli_parses_list_vcp_and_launch_flags() {
    let args = parse_args(["--List", "--UDP"]);
    assert!(args.list);
    assert!(args.use_udp);
    assert_eq!(args.validate_command(), Ok(()));

    let args = parse_args(["--All", "--VCP=0xD6:5"]);
    assert_eq!(
        args.vcp,
        Some(VcpArg {
            code: 0xD6,
            value: 5
        })
    );
    assert_eq!(args.validate_command(), Ok(()));

    assert_eq!(
        parse_vcp_arg("214:1"),
        Some(VcpArg {
            code: 214,
            value: 1
        })
    );
    assert_eq!(parse_vcp_arg("invalid"), None);

    let args = parse_args([
        "--show-on-start",
        "--mock",
        "--theme",
        "dark",
        "--expand-contrast",
        "--render-preview",
        "out.png",
        "--preview-tab",
        "Monitors",
        "--settings",
    ]);
    assert!(args.show_on_start);
    assert!(args.mock);
    assert_eq!(args.theme, Some(ThemeMode::Dark));
    assert!(args.expand_contrast);
    assert_eq!(args.render_preview.as_deref(), Some(Path::new("out.png")));
    assert_eq!(args.preview_tab.as_deref(), Some("monitors"));
    assert!(args.settings);
}

#[test]
fn cli_validates_missing_arguments() {
    assert_eq!(
        parse_args(["--Set=50"]).validate_command(),
        Err("Missing monitor argument.")
    );
    assert_eq!(
        parse_args(["--All"]).validate_command(),
        Err("Missing brightness argument.")
    );
}

#[test]
fn cli_command_roundtrips_json() {
    let cmd = parse_args([
        "--MonitorNum=1",
        "--Offset=10",
        "--Overlay",
        "--theme=light",
    ]);
    let json = serialize_command(&cmd).expect("serialize");
    let decoded = deserialize_command(&json).expect("deserialize");
    assert_eq!(decoded, cmd);
}

#[test]
fn autolaunch_command_builder_quotes_paths() {
    let cmd = build_launch_command(
        Path::new(r"C:\Program Files\Twinkle Tray\twinkle-tray-rs.exe"),
        &[],
    );
    assert_eq!(
        cmd,
        r#""C:\Program Files\Twinkle Tray\twinkle-tray-rs.exe""#
    );

    let cmd = build_launch_command(Path::new(r"C:\tt\app.exe"), &["--mock", "--some flag"]);
    assert_eq!(cmd, r#""C:\tt\app.exe" --mock "--some flag""#);
}

#[test]
fn accelerator_parser_handles_electron_strings() {
    assert_eq!(
        parse_accelerator("Ctrl+Alt+Up"),
        Ok(HotkeyCombo {
            modifiers: MOD_CONTROL | MOD_ALT,
            vk: 0x26,
        })
    );
    assert_eq!(
        parse_accelerator("CommandOrControl+Shift+B"),
        Ok(HotkeyCombo {
            modifiers: MOD_CONTROL | MOD_SHIFT,
            vk: b'B' as u32,
        })
    );
    assert_eq!(
        parse_accelerator("Super+F13"),
        Ok(HotkeyCombo {
            modifiers: MOD_WIN,
            vk: 0x7C,
        })
    );
    assert_eq!(
        parse_accelerator("F13"),
        Ok(HotkeyCombo {
            modifiers: 0,
            vk: 0x7C,
        })
    );
    assert_eq!(parse_accelerator(""), Err(HotkeyParseError::Empty));
    assert_eq!(
        parse_accelerator("Ctrl+Alt"),
        Err(HotkeyParseError::MissingKey)
    );
    assert_eq!(
        parse_accelerator("Ctrl+UnknownKey"),
        Err(HotkeyParseError::UnknownToken("UnknownKey".into()))
    );
    assert_eq!(
        parse_accelerator("BrightnessUp"),
        Ok(HotkeyCombo {
            modifiers: 0,
            vk: VK_BRIGHTNESS_UP,
        })
    );
    assert_eq!(
        parse_accelerator("Ctrl+BrightnessDown"),
        Ok(HotkeyCombo {
            modifiers: MOD_CONTROL,
            vk: VK_BRIGHTNESS_DOWN,
        })
    );
}

#[test]
fn accelerator_formatter_roundtrips_all_supported_keys() {
    let sample_vks: Vec<u32> = (0x41..=0x5A) // A-Z
        .chain(0x30..=0x39) // 0-9
        .chain(0x70..=0x87) // F1-F24
        .chain(0x60..=0x69) // Numpad0-Numpad9
        .chain([
            0x26, // Up
            0x28, // Down
            0x25, // Left
            0x27, // Right
            0x20, // Space
            0x0D, // Enter
            0x1B, // Escape
            0x09, // Tab
            0x08, // Backspace
            0x2E, // Delete
            0x2D, // Insert
            0x24, // Home
            0x23, // End
            0x21, // PageUp
            0x22, // PageDown
            0xBD, // -
            0xBB, // =
            0xBC, // ,
            0xBE, // .
            0xBF, // /
            0xBA, // ;
            0xDE, // '
            0xDB, // [
            0xDD, // ]
            0xDC, // \
            0xC0, // `
            0xAF, // VolumeUp
            0xAE, // VolumeDown
            0xAD, // VolumeMute
            0xB0, // MediaNextTrack
            0xB1, // MediaPreviousTrack
            0xB2, // MediaStop
            0xB3, // MediaPlayPause
            VK_BRIGHTNESS_DOWN,
            VK_BRIGHTNESS_UP,
            0x14, // CapsLock
            0x90, // NumLock
            0x91, // ScrollLock
            0x2C, // PrintScreen
            0x13, // Pause
        ])
        .collect();

    let mod_combos = [
        0,
        MOD_CONTROL,
        MOD_CONTROL | MOD_ALT,
        MOD_CONTROL | MOD_SHIFT | MOD_WIN,
        MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
    ];

    for vk in sample_vks {
        for mods in mod_combos {
            let combo = HotkeyCombo {
                modifiers: mods,
                vk,
            };
            let formatted = format_accelerator(combo)
                .unwrap_or_else(|| panic!("expected vk=0x{vk:02X} mods=0x{mods:X} to format"));
            let reparsed = parse_accelerator(&formatted)
                .unwrap_or_else(|e| panic!("failed to reparse {formatted:?}: {e}"));
            assert_eq!(
                reparsed,
                HotkeyCombo {
                    modifiers: mods & (MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_WIN),
                    vk,
                },
                "round-trip mismatch for {formatted:?}"
            );
        }
    }

    assert_eq!(
        format_accelerator(HotkeyCombo {
            modifiers: MOD_CONTROL | MOD_SHIFT,
            vk: VK_BRIGHTNESS_UP,
        }),
        Some("Ctrl+Shift+BrightnessUp".to_string())
    );
    assert_eq!(
        format_accelerator(HotkeyCombo {
            modifiers: 0,
            vk: VK_BRIGHTNESS_DOWN,
        }),
        Some("BrightnessDown".to_string())
    );

    // Standalone modifier keys must be rejected.
    for mod_vk in [
        0x10, 0x11, 0x12, 0x5B, 0x5C, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5,
    ] {
        assert!(is_modifier_vk(mod_vk));
        assert_eq!(
            format_accelerator(HotkeyCombo {
                modifiers: MOD_CONTROL,
                vk: mod_vk,
            }),
            None
        );
    }
}

// Parity tests matching tests/hotkey-cycle.test.cjs
#[test]
fn hotkey_cycle_offsets_use_selected_level() {
    let mut state = HotkeyCycleState::new();
    let cycle = [json!("20"), json!("50")];
    let mut brightness = 30u8;
    let mut writes = Vec::new();

    // press cycle -> 50
    if let Some(v) = state.next_value("cycle", &cycle) {
        brightness = apply_offset(v, 0.0);
        writes.push(brightness);
    }
    // press offset +5 -> 55
    brightness = apply_offset(brightness as f64, 5.0);
    writes.push(brightness);

    // press cycle -> 20
    if let Some(v) = state.next_value("cycle", &cycle) {
        brightness = apply_offset(v, 0.0);
        writes.push(brightness);
    }
    // press offset -5 -> 15
    brightness = apply_offset(brightness as f64, -5.0);
    writes.push(brightness);

    assert_eq!(writes, vec![50, 55, 20, 15]);
    assert_eq!(brightness, 15);
}

#[test]
fn hotkey_cycle_single_value_and_scroll_offset() {
    let mut state = HotkeyCycleState::new();
    let v = state.next_value("single", &[json!("40")]).unwrap();
    let b1 = apply_offset(v, 0.0);
    let b2 = apply_offset(b1 as f64, 2.0);
    assert_eq!(vec![b1, b2], vec![40, 42]);
}

#[test]
fn hotkey_cycle_invalid_values_and_legacy_zero_entry() {
    let mut state = HotkeyCycleState::new();
    for bad in [
        json!(""),
        json!(" "),
        json!(null),
        json!("invalid"),
        json!("Infinity"),
    ] {
        assert_eq!(parse_cycle_value(&bad), None);
        assert_eq!(state.next_value("bad", &[bad]), None);
    }

    let zero = state.next_value("zero", &[json!([0])]).unwrap();
    assert_eq!(zero, 0.0);
    assert_eq!(apply_offset(zero, 5.0), 5);
}

#[test]
fn hotkey_cycle_with_tolerance_resets_when_far() {
    let mut state = HotkeyCycleState::new();
    let values = [10.0, 50.0, 90.0];
    assert_eq!(
        state.next_brightness_with_tolerance("h", 10, &values, 2.0),
        Some(50)
    );
    assert_eq!(
        state.next_brightness_with_tolerance("h", 51, &values, 2.0),
        Some(90)
    );
    // Current brightness far from 90 -> reset to index 0 (10)
    assert_eq!(
        state.next_brightness_with_tolerance("h", 25, &values, 2.0),
        Some(10)
    );
}

#[test]
fn window_helpers_map_wheel_and_tray_classes() {
    assert_eq!(wheel_delta_to_brightness_step(120, 2), 2);
    assert_eq!(wheel_delta_to_brightness_step(-240, 5), -10);
    assert_eq!(wheel_delta_to_brightness_step(0, 2), 0);
    assert_eq!(wheel_delta_to_brightness_step(60, 3), 3);
    assert_eq!(wheel_delta_to_brightness_step(-60, 3), -3);

    assert!(is_tray_window_class("Shell_TrayWnd"));
    assert!(is_tray_window_class("NotifyIconOverflowWindow"));
    assert!(!is_tray_window_class("Notepad"));

    assert!(point_in_rect(100, 1050, 0, 1040, 1920, 1080));
    assert!(!point_in_rect(1920, 1050, 0, 1040, 1920, 1080));
    assert!(!point_in_rect(100, 500, 0, 1040, 1920, 1080));
}

#[test]
fn pipe_parser_handles_json_and_cli_lines() {
    assert_eq!(
        split_command_line(r#"--MonitorID="UID 1" --Set=42"#),
        vec!["--MonitorID=UID 1", "--Set=42"]
    );

    let list_json = parse_pipe_line(r#"{"type":"list","data":false}"#).unwrap();
    assert!(list_json.list);

    let cli_json = serialize_command(&parse_args(["--All", "--Offset=-10"])).unwrap();
    let decoded = parse_pipe_line(&cli_json).unwrap();
    assert!(decoded.all);
    assert_eq!(decoded.brightness, Some(BrightnessOp::Offset(-10)));

    let raw = parse_pipe_line("--MonitorNum=2 --Set=80 --Overlay").unwrap();
    assert_eq!(raw.monitor_num, Some(2));
    assert_eq!(raw.brightness, Some(BrightnessOp::Set(80)));
    assert!(raw.overlay);

    assert_eq!(parse_pipe_line("   "), None);
    assert_eq!(parse_pipe_line(r#"{"type":"unknown"}"#), None);
}

#[test]
fn named_pipe_server_roundtrip_and_clean_shutdown() {
    let pipe_name = format!(r"\\.\pipe\twinkle-tray-rs-test-{}", std::process::id());
    let (mut server, rx) = NamedPipeServer::start(&pipe_name, 0, 0).expect("start pipe server");

    let pipe_client_name = pipe_name.clone();
    let client = std::thread::spawn(move || {
        // Retry briefly while server creates the first pipe instance.
        for _ in 0..20 {
            if let Ok(resp) = send_pipe_command(&pipe_client_name, "--List") {
                return resp;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("client could not connect to test pipe");
    });

    let req = rx
        .recv_timeout(std::time::Duration::from_secs(3))
        .expect("receive request");
    assert!(req.args.list);
    req.reply
        .send(r#"[{"num":1,"brightness":70}]"#.to_string())
        .unwrap();

    let resp = client.join().unwrap();
    assert_eq!(resp, r#"[{"num":1,"brightness":70}]"#);

    server.shutdown();
}

#[test]
fn udp_command_server_roundtrip_and_clean_shutdown() {
    use std::net::UdpSocket;
    use std::time::Duration;

    let (mut server, rx) = UdpCommandServer::start("127.0.0.1:0", 0, 0).expect("start udp server");
    let addr = server.local_addr();

    let client = UdpSocket::bind("127.0.0.1:0").expect("bind client");
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set timeout");

    // Test JSON list command
    client
        .send_to(br#"{"type":"list","data":false}"#, addr)
        .unwrap();
    let req = rx.recv_timeout(Duration::from_secs(2)).expect("recv list");
    assert!(req.args.list);
    req.reply
        .send(r#"[{"num":1,"brightness":55}]"#.to_string())
        .unwrap();

    let mut buf = [0u8; 512];
    let (n, _) = client.recv_from(&mut buf).expect("recv list reply");
    assert_eq!(&buf[..n], br#"[{"num":1,"brightness":55}]"#);

    // Test CLI set command
    client.send_to(b"--All --Set=80", addr).unwrap();
    let req = rx.recv_timeout(Duration::from_secs(2)).expect("recv set");
    assert!(req.args.all);
    assert_eq!(req.args.brightness, Some(BrightnessOp::Set(80)));
    req.reply.send("OK".to_string()).unwrap();

    let (n, _) = client.recv_from(&mut buf).expect("recv set reply");
    assert_eq!(&buf[..n], b"OK");

    server.shutdown();
}

#[test]
fn cli_and_pipe_parsers_handle_multibyte_utf8_boundaries_without_panicking() {
    // Multi-byte UTF-8 characters and U+FFFD straddling prefix byte lengths 6, 8, 9, 12, 13, 14, 17.
    let payloads = [
        "-----😀",
        "-------😀",
        "--------😀",
        "-----------😀",
        "------------😀",
        "-------------😀",
        "----------------😀",
        "--Set\u{FFFD}50",
        "--Theme\u{FFFD}dark",
        "--Offset\u{FFFD}10",
        "--MonitorID\u{FFFD}1",
        "--MonitorNum\u{FFFD}1",
        "--Preview-Tab\u{FFFD}x",
        "--Render-Preview\u{FFFD}x",
        "日本語テスト文字列テスト",
        "\u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD}",
    ];

    for payload in payloads {
        let _ = parse_args([payload]);
        let _ = parse_pipe_line(payload);
    }

    // Non-ASCII values after valid ASCII prefixes must still slice cleanly.
    let args = parse_args(["--MonitorID=\"日本語\"", "--Set=42"]);
    assert_eq!(args.monitor_id.as_deref(), Some("日本語"));
    assert_eq!(args.brightness, Some(BrightnessOp::Set(42)));
}

#[test]
fn named_pipe_server_rejects_duplicate_instance_while_running() {
    let pipe_name = format!(r"\\.\pipe\twinkle-tray-rs-dup-{}", std::process::id());
    let (mut first, _rx) = NamedPipeServer::start(&pipe_name, 0, 0).expect("start first pipe");

    let second = NamedPipeServer::start(&pipe_name, 0, 0);
    assert!(
        second.is_err(),
        "second NamedPipeServer on the same pipe name must fail while first is running"
    );

    first.shutdown();
}

#[test]
fn named_pipe_server_recovers_from_stalled_client_and_shuts_down_promptly() {
    use std::fs::OpenOptions;
    use std::time::{Duration, Instant};

    let pipe_name = format!(r"\\.\pipe\twinkle-tray-rs-stall-{}", std::process::id());
    let (mut server, rx) = NamedPipeServer::start(&pipe_name, 0, 0).expect("start pipe server");

    // Open a stalled client handle without writing any bytes.
    let _stalled = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&pipe_name)
        .expect("connect stalled client");

    // A second client should succeed once the server's bounded read timeout expires.
    let pipe_client_name = pipe_name.clone();
    let client = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            if let Ok(resp) = send_pipe_command(&pipe_client_name, "--List") {
                if !resp.is_empty() {
                    return resp;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("second client could not complete request after stalled client timeout");
    });

    let req = rx
        .recv_timeout(Duration::from_secs(6))
        .expect("receive request from second client");
    assert!(req.args.list);
    req.reply.send(r#"[{"num":1}]"#.to_string()).unwrap();

    let resp = client.join().unwrap();
    assert_eq!(resp, r#"[{"num":1}]"#);

    // Connect another stalled client and verify shutdown completes promptly without hanging.
    let _stalled2 = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&pipe_name)
        .expect("connect second stalled client");
    std::thread::sleep(Duration::from_millis(50));

    let shutdown_start = Instant::now();
    server.shutdown();
    assert!(
        shutdown_start.elapsed() < Duration::from_secs(1),
        "shutdown should interrupt stalled client promptly"
    );
}

#[test]
fn udp_command_server_rejects_non_loopback_bind_by_default() {
    let res = UdpCommandServer::start("0.0.0.0:0", 0, 0);
    assert!(
        res.is_err(),
        "UdpCommandServer::start must reject non-loopback bind addresses by default"
    );
}

#[test]
fn udp_command_server_enforces_optional_auth_token() {
    use std::net::UdpSocket;
    use std::time::Duration;

    let (mut server, rx) = UdpCommandServer::start_with_options(
        "127.0.0.1:0",
        0,
        0,
        Some("super-secret".to_string()),
        false,
    )
    .expect("start authenticated udp server");
    let addr = server.local_addr();

    let client = UdpSocket::bind("127.0.0.1:0").expect("bind client");
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set timeout");
    let mut buf = [0u8; 512];

    // Missing token is rejected.
    client.send_to(b"--List", addr).unwrap();
    let (n, _) = client.recv_from(&mut buf).expect("recv unauthorized");
    assert_eq!(&buf[..n], br#"{"error":"unauthorized"}"#);
    assert!(rx.try_recv().is_err());

    // Wrong token is rejected.
    client.send_to(b"token=wrong-secret --List", addr).unwrap();
    let (n, _) = client.recv_from(&mut buf).expect("recv wrong token");
    assert_eq!(&buf[..n], br#"{"error":"unauthorized"}"#);
    assert!(rx.try_recv().is_err());

    // Oversized token header is rejected cleanly.
    let huge = format!("token={} --List", "a".repeat(1024));
    client.send_to(huge.as_bytes(), addr).unwrap();
    let (n, _) = client.recv_from(&mut buf).expect("recv oversized token");
    assert_eq!(&buf[..n], br#"{"error":"unauthorized"}"#);
    assert!(rx.try_recv().is_err());

    // Valid text token succeeds.
    client
        .send_to(b"token=super-secret --All --Set=65", addr)
        .unwrap();
    let req = rx.recv_timeout(Duration::from_secs(2)).expect("recv auth");
    assert!(req.args.all);
    assert_eq!(req.args.brightness, Some(BrightnessOp::Set(65)));
    req.reply.send("ok".to_string()).unwrap();
    let (n, _) = client.recv_from(&mut buf).expect("recv ok");
    assert_eq!(&buf[..n], b"ok");

    // Valid JSON token succeeds.
    client
        .send_to(
            br#"{"token":"super-secret","type":"list","data":false}"#,
            addr,
        )
        .unwrap();
    let req = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("recv json auth");
    assert!(req.args.list);
    req.reply.send("[]".to_string()).unwrap();
    let (n, _) = client.recv_from(&mut buf).expect("recv json list");
    assert_eq!(&buf[..n], b"[]");

    server.shutdown();
}

#[test]
fn udp_wakeup_target_addr_maps_unspecified_addresses_to_loopback() {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
    use tt_platform::udp::wakeup_target_addr;

    assert_eq!(
        wakeup_target_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, 14715))),
        SocketAddr::from((Ipv4Addr::LOCALHOST, 14715))
    );
    assert_eq!(
        wakeup_target_addr(SocketAddr::from((Ipv6Addr::LOCALHOST, 14715))),
        SocketAddr::from((Ipv6Addr::LOCALHOST, 14715))
    );
    assert_eq!(
        wakeup_target_addr(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 14715))),
        SocketAddr::from((Ipv4Addr::LOCALHOST, 14715))
    );
    assert_eq!(
        wakeup_target_addr(SocketAddr::from((Ipv6Addr::UNSPECIFIED, 14715))),
        SocketAddr::from((Ipv6Addr::LOCALHOST, 14715))
    );
    let lan_addr = SocketAddr::from(([192, 168, 1, 50], 14715));
    assert_eq!(wakeup_target_addr(lan_addr), lan_addr);
}

#[test]
fn udp_command_server_shuts_down_promptly_on_unspecified_bind_addr() {
    use std::time::{Duration, Instant};

    let (mut server, _rx) = UdpCommandServer::start_with_options("0.0.0.0:0", 0, 0, None, true)
        .expect("start udp server on 0.0.0.0:0");
    assert!(server.local_addr().ip().is_unspecified());
    assert_ne!(server.local_addr().port(), 0);

    let start = Instant::now();
    server.shutdown();
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "shutdown on 0.0.0.0:0 should unblock recv_from promptly"
    );
}

#[test]
fn cli_strict_parser_supports_new_flags_and_space_separated_syntax() {
    use tt_platform::{format_help_text, parse_args_strict};

    let help = parse_args_strict(["--Help"]).expect("parse --Help");
    assert!(help.help);
    let help_short = parse_args_strict(["-h"]).expect("parse -h");
    assert!(help_short.help);
    assert!(format_help_text().contains("--TurnOffDisplays"));
    assert!(format_help_text().contains("--Contrast"));
    assert!(format_help_text().contains("--Volume"));
    assert!(format_help_text().contains("--Input"));

    let ver = parse_args_strict(["--version"]).expect("parse --version");
    assert!(ver.version);
    let ver_short = parse_args_strict(["-V"]).expect("parse -V");
    assert!(ver_short.version);

    let sleep = parse_args_strict(["--TurnOffDisplays"]).expect("parse --TurnOffDisplays");
    assert!(sleep.turn_off_displays);
    assert!(sleep.is_action_command());
    assert_eq!(sleep.validate_command(), Ok(()));

    // Space-separated values (case-insensitive)
    let space = parse_args_strict([
        "--monitornum",
        "1",
        "--contrast",
        "70",
        "--volume",
        "40",
        "--input",
        "0x0F",
        "--overlay",
    ])
    .expect("parse space-separated flags");
    assert_eq!(space.monitor_num, Some(1));
    assert_eq!(space.contrast, Some(70));
    assert_eq!(space.volume, Some(40));
    assert_eq!(space.input, Some(0x0F));
    assert!(space.overlay);
    assert_eq!(space.validate_command(), Ok(()));

    // Equals syntax
    let eq = parse_args_strict([
        "--MonitorID=DELA1C2",
        "--Contrast=55",
        "--Volume=30",
        "--Input=17",
        "--VCP=0x10:80",
    ])
    .expect("parse equals flags");
    assert_eq!(eq.monitor_id.as_deref(), Some("DELA1C2"));
    assert_eq!(eq.contrast, Some(55));
    assert_eq!(eq.volume, Some(30));
    assert_eq!(eq.input, Some(17));
    assert_eq!(
        eq.vcp,
        Some(VcpArg {
            code: 0x10,
            value: 80
        })
    );
    assert_eq!(eq.validate_command(), Ok(()));

    // Standalone preview flags remain accepted in strict mode
    let preview = parse_args_strict([
        "--render-preview",
        "out.png",
        "--preview-overlay",
        "--classic",
    ])
    .expect("parse preview flags");
    assert!(preview.preview_overlay);
    assert!(preview.classic);
}

#[test]
fn cli_strict_parser_rejects_unknown_flags_and_malformed_values() {
    use tt_platform::parse_args_strict;

    assert!(parse_args_strict(["--unknown"]).is_err());
    assert!(parse_args_strict(["--Set=abc"]).is_err());
    assert!(parse_args_strict(["--MonitorNum=foo"]).is_err());
    assert!(parse_args_strict(["--MonitorNum=0"]).is_err());
    assert!(parse_args_strict(["--Set"]).is_err());
    assert!(parse_args_strict(["--Contrast=150"]).is_err());
    assert!(parse_args_strict(["--Volume=-5"]).is_err());
    assert!(parse_args_strict(["--Input=notanumber"]).is_err());
    assert!(parse_args_strict(["--VCP=bad"]).is_err());
    assert!(parse_args_strict(["--theme=neon"]).is_err());

    // Combining --Set without a target with --Overlay must still fail validation.
    let missing_target = parse_args_strict(["--Set", "50", "--Overlay"]).unwrap();
    assert_eq!(
        missing_target.validate_command(),
        Err("Missing monitor argument.")
    );
}

#[test]
fn pipe_strict_parsing_rejects_invalid_cli_and_missing_targets() {
    use tt_platform::parse_pipe_line_strict;

    assert!(parse_pipe_line_strict("--All --Set 50").is_ok());
    assert!(parse_pipe_line_strict("--MonitorNum 1 --Contrast 70").is_ok());
    assert!(parse_pipe_line_strict(r#"{"type":"turnoffdisplays"}"#).is_ok());
    assert!(parse_pipe_line_strict("--unknown").is_err());
    assert!(parse_pipe_line_strict("--Set=abc").is_err());
}
