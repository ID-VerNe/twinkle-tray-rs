use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use tt_core::{
    apply_linked_delta, apply_linked_delta_with_anchor, apply_linked_delta_with_settings,
    apply_set_all, average_tray_brightness, clamp_percent, clamp_software_brightness,
    decode_json_line, effective_level, encode_json_line, format_tray_tooltip, get_calibrated_value,
    get_volume_maximum, is_vcp_code_allowed, lerp_step, load_settings, percent_to_raw,
    percent_to_sdr_nits, raw_to_percent, raw_to_percent_range, remap_from_hardware,
    remap_to_hardware, resolve_calibration_points, resolve_remap, save_settings, scale_volume,
    sdr_nits_to_percent, set_monitor_remap, split_extended_minimum, unscale_volume,
    uses_gamma_slider, AdjustmentTimeRule, AppSettings, BackdropMode, DdcQuarantine, DdcSentinel,
    Event, HotkeyBinding, MonitorInfo, MonitorType, OverlayStyle, Request, Response,
    RotatingLogger, StoragePaths, ThemeMode, TransactionalFileSaver, WorkerConfig, WorkerMessage,
    DEFAULT_ALLOWED_VCP_CODES,
};

fn temp_file(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir()
        .join("tt_core_tests")
        .join(format!("{name}_{nanos}"))
}

#[test]
fn protocol_json_lines_roundtrip() {
    let reqs = vec![
        Request::Ping,
        Request::Enumerate {
            include_capabilities: true,
        },
        Request::SetBrightness {
            id: "DISPLAY\\TEST\\1".to_string(),
            value: 75,
        },
        Request::SetContrast {
            id: "DISPLAY\\TEST\\1".to_string(),
            value: 60,
        },
        Request::SetVolume {
            id: "DISPLAY\\TEST\\1".to_string(),
            value: 40,
        },
        Request::SetMute {
            id: "DISPLAY\\TEST\\1".to_string(),
            muted: true,
        },
        Request::SetInput {
            id: "DISPLAY\\TEST\\1".to_string(),
            code: 0x0F,
        },
        Request::SetPower {
            id: "DISPLAY\\TEST\\1".to_string(),
            on: false,
        },
        Request::SetSdrWhiteLevel {
            id: "DISPLAY\\TEST\\1".to_string(),
            percent: 50,
        },
        Request::SetGammaBrightness {
            id: "DISPLAY\\TEST\\1".to_string(),
            percent: 65,
        },
        Request::SetVcpFeature {
            id: "DISPLAY\\TEST\\1".to_string(),
            code: 0xD6,
            value: 5,
        },
        Request::GetVcpFeature {
            id: "DISPLAY\\TEST\\1".to_string(),
            code: 0x60,
        },
        Request::RefreshAll,
        Request::Shutdown,
    ];
    for req in reqs {
        let line = encode_json_line(&req).unwrap();
        assert!(line.ends_with('\n'));
        assert!(!line[..line.len() - 1].contains('\n'));
        let decoded: Request = decode_json_line(&line).unwrap();
        assert_eq!(decoded, req);
    }

    let monitors = MonitorInfo::mock_monitors();
    let resps = vec![
        Response::Ready,
        Response::Pong,
        Response::Monitors(monitors.clone()),
        Response::BrightnessUpdated {
            id: "DISPLAY\\TEST\\1".to_string(),
            value: 80,
            raw: 160,
            channel: tt_core::BrightnessChannel::Hardware,
        },
        Response::BrightnessUpdated {
            id: "DISPLAY\\TEST\\1".to_string(),
            value: 60,
            raw: 320,
            channel: tt_core::BrightnessChannel::Sdr,
        },
        Response::BrightnessUpdated {
            id: "DISPLAY\\TEST\\1".to_string(),
            value: 45,
            raw: 45,
            channel: tt_core::BrightnessChannel::Gamma,
        },
        Response::FeatureUpdated {
            id: "DISPLAY\\TEST\\1".to_string(),
            code: 0x62,
            value: 42,
            max: 100,
        },
        Response::Error {
            code: "ddc_failed".to_string(),
            message: "timeout".to_string(),
            monitor_id: None,
        },
        Response::Error {
            code: "io_error".to_string(),
            message: "bus busy".to_string(),
            monitor_id: Some("DISPLAY\\TEST\\1".to_string()),
        },
    ];
    for resp in resps {
        let line = encode_json_line(&resp).unwrap();
        assert!(line.ends_with('\n'));
        let decoded: Response = decode_json_line(&line).unwrap();
        assert_eq!(decoded, resp);
    }

    // Backward compatibility: legacy Response::Error without monitor_id still deserializes.
    let legacy = r#"{"error":{"code":"ddc_failed","message":"timeout"}}"#;
    let decoded_legacy: Response = decode_json_line(legacy).unwrap();
    assert_eq!(
        decoded_legacy,
        Response::Error {
            code: "ddc_failed".to_string(),
            message: "timeout".to_string(),
            monitor_id: None,
        }
    );

    let events = vec![Event::WorkerWarning {
        message: "fallback".to_string(),
    }];
    for ev in events {
        let line = encode_json_line(&ev).unwrap();
        let decoded: Event = decode_json_line(&line).unwrap();
        assert_eq!(decoded, ev);
    }
}

#[test]
fn settings_defaults_roundtrip_and_compat() {
    let defaults = AppSettings::default();
    assert_eq!(defaults.theme, ThemeMode::System);
    assert_eq!(defaults.backdrop, BackdropMode::Mica);
    assert_eq!(defaults.language, "system");
    assert!(!defaults.auto_launch);
    assert!(!defaults.compact_panel);
    assert!(!defaults.linked_levels);
    assert!(defaults.check_time_at_startup);
    assert!(!defaults.check_time_at_startup_after_sleep);
    assert!(defaults.hotkeys_break_linked_levels);
    assert_eq!(defaults.panel_width, 356);
    assert!(!defaults.use_acrylic);
    assert!(defaults.show_percentage);
    assert!(!defaults.hide_closed_lid);
    assert_eq!(defaults.poll_interval_ms, 500);
    assert_eq!(defaults.overlay_timeout_ms, 3000);
    assert_eq!(defaults.overlay_style, OverlayStyle::Win11);
    assert_eq!(defaults.scroll_amount, 2);
    assert_eq!(defaults.hotkey_percent, 10);
    assert!(!defaults.use_mock_monitors);
    assert_eq!(defaults.tray_icon_style, "sun");
    assert_eq!(defaults.override_taskbar_position, None);
    assert_eq!(defaults.override_taskbar_gap, None);
    assert_eq!(defaults.suncalc_lat, 0.0);
    assert_eq!(defaults.suncalc_lon, 0.0);
    assert!(!defaults.udp_enabled);
    assert_eq!(defaults.udp_port, 14715);
    assert_eq!(defaults.udp_auth_token, None);
    assert!(!defaults.allow_arbitrary_vcp);
    assert_eq!(defaults.sleep_action, "ps");
    assert_eq!(defaults.ddc_power_off_value, 5);
    assert!(defaults.enable_contrast);
    assert!(defaults.enable_volume);
    assert!(defaults.enable_input_switch);
    assert!(defaults.enable_power);

    let path = temp_file("settings.json");
    assert_eq!(load_settings(&path), defaults);

    let custom = AppSettings {
        theme: ThemeMode::Dark,
        backdrop: BackdropMode::Acrylic,
        overlay_style: OverlayStyle::Classic,
        language: "zh_Hans".to_string(),
        auto_launch: true,
        compact_panel: true,
        linked_levels: true,
        use_acrylic: true,
        show_percentage: false,
        panel_width: 380,
        overlay_timeout_ms: 2500,
        hidden_displays: vec!["laptop".to_string()],
        hotkeys: vec![HotkeyBinding {
            id: "up".to_string(),
            name: "Increase".to_string(),
            accelerator: "Ctrl+Alt+Up".to_string(),
            action: "offset:+10".to_string(),
            enabled: true,
            ..Default::default()
        }],
        adjustment_times: vec![AdjustmentTimeRule {
            time: "22:00".to_string(),
            brightness: 25,
            sun_event: Some("sunset".to_string()),
            offset_minutes: -15,
            ..Default::default()
        }],
        suncalc_lat: 39.9042,
        suncalc_lon: 116.4074,
        tray_icon_style: "percent".to_string(),
        override_taskbar_position: Some("bottom".to_string()),
        override_taskbar_gap: Some(12),
        udp_enabled: true,
        udp_port: 14720,
        udp_auth_token: Some("secret-token-123".to_string()),
        allow_arbitrary_vcp: true,
        ..AppSettings::default()
    };
    save_settings(&path, &custom).unwrap();
    assert_eq!(load_settings(&path), custom);

    fs::write(&path, "{not valid json").unwrap();
    assert_eq!(load_settings(&path), defaults);

    // Partial older config deserializes cleanly with new defaults.
    fs::write(&path, r#"{"theme":"light","panel_width":356}"#).unwrap();
    let partial = load_settings(&path);
    assert_eq!(partial.theme, ThemeMode::Light);
    assert_eq!(partial.language, "system");
    assert!(partial.enable_volume);
    assert_eq!(partial.overlay_style, OverlayStyle::Win11);
    assert_eq!(partial.udp_auth_token, None);
    assert!(!partial.allow_arbitrary_vcp);

    let _ = fs::remove_file(&path);
}

#[test]
fn vcp_allowlist_blocks_disruptive_codes_by_default() {
    assert_eq!(DEFAULT_ALLOWED_VCP_CODES, &[0x10, 0x12, 0x60, 0x62, 0x8D]);

    for &code in DEFAULT_ALLOWED_VCP_CODES {
        assert!(
            is_vcp_code_allowed(code, false),
            "expected VCP code 0x{code:02X} to be allowlisted"
        );
        assert!(is_vcp_code_allowed(code, true));
    }

    // Disruptive / arbitrary VCP codes (factory reset 0x04, power mode 0xD6, etc.)
    for code in [0x04u8, 0x05, 0x06, 0x08, 0xD6, 0xFF] {
        assert!(
            !is_vcp_code_allowed(code, false),
            "expected VCP code 0x{code:02X} to be blocked by default"
        );
        assert!(
            is_vcp_code_allowed(code, true),
            "expected VCP code 0x{code:02X} to be allowed when allow_arbitrary_vcp is true"
        );
    }
}

#[test]
fn brightness_scaling_matches_twinkle_tray_cases() {
    for (raw, max, expected) in [
        (25, 50, 50),
        (50, 50, 100),
        (150, 200, 75),
        (30, 100, 30),
        (20, 0, 20),
        (20, 50, 40),
    ] {
        assert_eq!(raw_to_percent(raw, max), expected, "{raw}/{max}");
    }

    assert_eq!(raw_to_percent_range(50, 20, 80), 50);
    assert_eq!(raw_to_percent_range(10, 20, 80), 0);
    assert_eq!(raw_to_percent_range(99, 20, 80), 100);

    assert_eq!(percent_to_raw(0, 0, 100), 0);
    assert_eq!(percent_to_raw(50, 0, 50), 25);
    assert_eq!(percent_to_raw(75, 0, 200), 150);
    assert_eq!(percent_to_raw(50, 20, 80), 50);
    assert_eq!(percent_to_raw(150, 0, 100), 100);

    assert_eq!(percent_to_sdr_nits(0), 80.0);
    assert_eq!(percent_to_sdr_nits(100), 480.0);
    assert_eq!(sdr_nits_to_percent(280.0), 50);

    assert_eq!(clamp_software_brightness(5), 20);
    assert_eq!(clamp_software_brightness(55), 55);
    assert_eq!(clamp_software_brightness(120), 100);

    assert_eq!(clamp_percent(-10), 0);
    assert_eq!(clamp_percent(42), 42);
    assert_eq!(clamp_percent(140), 100);
}

#[test]
fn volume_scaling() {
    // Volume 0xFFFF workaround when current reading <= 100
    assert_eq!(get_volume_maximum(42, 0xFFFF, None), 100);
    assert_eq!(get_volume_maximum(500, 0xFFFF, None), 0xFFFF);
    assert_eq!(get_volume_maximum(42, 0xFFFF, Some(200)), 200);
    assert_eq!(get_volume_maximum(0, 0, None), 100);

    assert_eq!(scale_volume(50.0, 42, 0xFFFF, None, 0.0, 100.0), 50);
    assert_eq!(scale_volume(50.0, 10, 200, None, 0.0, 100.0), 100);
    assert!((unscale_volume(100.0, 200, None, 0.0, 100.0) - 50.0).abs() < 1e-6);
}

#[test]
fn tray_percentage_and_tooltip() {
    let monitors = vec![
        MonitorInfo {
            id: "left".to_string(),
            key: "left".to_string(),
            brightness: 54,
            ..Default::default()
        },
        MonitorInfo {
            id: "right".to_string(),
            key: "right".to_string(),
            brightness: 54,
            ..Default::default()
        },
        MonitorInfo {
            id: "laptop".to_string(),
            key: "laptop".to_string(),
            brightness: 0,
            monitor_type: MonitorType::Wmi,
            ..Default::default()
        },
    ];
    let mut settings = AppSettings::default();
    assert_eq!(average_tray_brightness(&monitors, &settings), Some(36));
    assert_eq!(
        format_tray_tooltip(&monitors, &settings, false),
        "Twinkle Tray (36%)"
    );

    settings.hidden_displays.push("laptop".to_string());
    assert_eq!(
        format_tray_tooltip(&monitors, &settings, false),
        "Twinkle Tray (54%)"
    );

    let gamma_mon = MonitorInfo {
        id: "gamma".to_string(),
        key: "gamma".to_string(),
        brightness: 30,
        gamma_brightness: Some(50),
        is_hdr: false,
        ..Default::default()
    };
    settings.gamma_as_main_slider.push("gamma".to_string());
    assert!(uses_gamma_slider(&gamma_mon, &settings));
    assert_eq!(average_tray_brightness(&[gamma_mon], &settings), Some(50));

    assert_eq!(
        format_tray_tooltip(&[], &settings, true),
        "Twinkle Tray (Dev)"
    );
    assert_eq!(format_tray_tooltip(&[], &settings, false), "Twinkle Tray");
}

#[test]
fn linked_brightness_and_set_all() {
    let monitors = vec![
        MonitorInfo {
            id: "laptop".to_string(),
            key: "laptop".to_string(),
            brightness: 0,
            disabled: true,
            monitor_type: MonitorType::Wmi,
            ..Default::default()
        },
        MonitorInfo {
            id: "left".to_string(),
            key: "left".to_string(),
            brightness: 80,
            ..Default::default()
        },
        MonitorInfo {
            id: "right".to_string(),
            key: "right".to_string(),
            brightness: 60,
            ..Default::default()
        },
    ];

    assert_eq!(
        apply_linked_delta(&monitors, 2, true),
        vec![("left".to_string(), 82), ("right".to_string(), 82)]
    );
    assert_eq!(
        apply_linked_delta(&monitors, 5, false),
        vec![("left".to_string(), 85), ("right".to_string(), 65)]
    );
    assert_eq!(
        apply_set_all(&monitors, 120),
        vec![("left".to_string(), 100), ("right".to_string(), 100)]
    );

    // Settings-aware linked delta respects hidden displays and HDR SDR white level.
    let hdr_monitors = vec![
        MonitorInfo {
            id: "hdr".to_string(),
            key: "hdr".to_string(),
            brightness: 90,
            is_hdr: true,
            sdr_white_level_nits: Some(percent_to_sdr_nits(30)),
            ..Default::default()
        },
        MonitorInfo {
            id: "hidden".to_string(),
            key: "hidden".to_string(),
            brightness: 10,
            ..Default::default()
        },
        MonitorInfo {
            id: "std".to_string(),
            key: "std".to_string(),
            brightness: 70,
            ..Default::default()
        },
    ];
    let settings = AppSettings {
        hidden_displays: vec!["hidden".to_string()],
        sdr_as_main_slider: vec!["hdr".to_string()],
        ..Default::default()
    };
    assert_eq!(
        apply_linked_delta_with_settings(&hdr_monitors, &settings, 2, true),
        vec![("hdr".to_string(), 32), ("std".to_string(), 32)]
    );
}

#[test]
fn mock_monitors_contain_rich_features() {
    let mocks = MonitorInfo::mock_monitors();
    assert_eq!(mocks.len(), 2);
    assert!(mocks[0].supports_contrast);
    assert!(mocks[0].supports_volume);
    assert!(mocks[0].supports_mute);
    assert!(mocks[0].supports_power);
    assert!(mocks[0].supports_input);
    assert_eq!(mocks[0].inputs.len(), 4);
    assert!(mocks[1].is_internal);
}

#[test]
fn lerp_step_converges_and_snaps() {
    let next = lerp_step(0.0, 100.0, 0.25);
    assert!((next - 25.0).abs() < 1e-4);
    assert_eq!(lerp_step(99.95, 100.0, 0.5), 100.0);
    assert_eq!(lerp_step(20.0, 80.0, 2.0), 80.0);
    assert_eq!(lerp_step(20.0, 80.0, -1.0), 20.0);
}

#[test]
fn sentinel_tracks_begin_end_and_guard() {
    let path = temp_file("ddc-unstable.json");
    let sentinel = DdcSentinel::new(&path);
    assert!(sentinel.was_previous_run_unstable().is_none());

    sentinel
        .begin("DISPLAY\\A", "GetMonitorBrightness")
        .unwrap();
    let state = sentinel.was_previous_run_unstable().unwrap();
    assert!(state.active);
    assert_eq!(state.monitor_id, "DISPLAY\\A");
    assert_eq!(state.operation, "GetMonitorBrightness");

    sentinel.end().unwrap();
    assert!(sentinel.was_previous_run_unstable().is_none());

    {
        let _guard = sentinel.guard("DISPLAY\\B", "SetVCPFeature").unwrap();
        assert!(sentinel.was_previous_run_unstable().is_some());
    }
    assert!(sentinel.was_previous_run_unstable().is_none());
}

#[test]
fn sentinel_concurrent_guards_keep_file_until_last_drops() {
    let path = temp_file("ddc-unstable-concurrent.json");
    let sentinel = DdcSentinel::new(&path);

    let g1 = sentinel.guard("DISPLAY\\MON1", "probe_ddc").unwrap();
    let g2 = sentinel.guard("DISPLAY\\MON2", "probe_ddc").unwrap();
    assert_eq!(sentinel.active_count(), 2);
    assert!(sentinel.was_previous_run_unstable().is_some());

    // Dropping the first guard must NOT remove the sentinel while g2 is active.
    drop(g1);
    assert_eq!(sentinel.active_count(), 1);
    let remaining = sentinel
        .was_previous_run_unstable()
        .expect("sentinel must remain active while second guard is held");
    assert_eq!(remaining.monitor_id, "DISPLAY\\MON2");

    // Dropping the last guard removes the sentinel file.
    drop(g2);
    assert_eq!(sentinel.active_count(), 0);
    assert!(sentinel.was_previous_run_unstable().is_none());

    // Multi-threaded overlapping guards with cloned sentinel handles.
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
    let mut handles = Vec::new();
    for i in 0..4 {
        let s = sentinel.clone();
        let b = barrier.clone();
        handles.push(std::thread::spawn(move || {
            let guard = s.guard(&format!("DISPLAY\\T{i}"), "probe_ddc").unwrap();
            b.wait();
            assert!(s.was_previous_run_unstable().is_some());
            b.wait();
            guard.finish().unwrap();
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(sentinel.active_count(), 0);
    assert!(sentinel.was_previous_run_unstable().is_none());
}

#[test]
fn remap_helpers_resolve_set_and_convert() {
    let mut settings = AppSettings::default();
    let monitor = MonitorInfo {
        id: "DISPLAY\\ID\\1".to_string(),
        key: "KEY_1".to_string(),
        name: "Dell U2723QE".to_string(),
        ..Default::default()
    };

    assert_eq!(resolve_remap(&settings, &monitor), (0, 100));

    // Precedence: name < key < id
    set_monitor_remap(&mut settings, "Dell U2723QE", 10, 90);
    assert_eq!(resolve_remap(&settings, &monitor), (10, 90));

    set_monitor_remap(&mut settings, "KEY_1", 15, 85);
    assert_eq!(resolve_remap(&settings, &monitor), (15, 85));

    set_monitor_remap(&mut settings, "DISPLAY\\ID\\1", 20, 80);
    assert_eq!(resolve_remap(&settings, &monitor), (20, 80));

    // Setting back to full range removes the entry.
    set_monitor_remap(&mut settings, "DISPLAY\\ID\\1", 0, 100);
    assert!(!settings.remaps.contains_key("DISPLAY\\ID\\1"));

    // Linear mapping roundtrip.
    assert_eq!(remap_to_hardware(0, 20, 80), 20);
    assert_eq!(remap_to_hardware(50, 20, 80), 50);
    assert_eq!(remap_to_hardware(100, 20, 80), 80);
    assert_eq!(remap_from_hardware(20, 20, 80), 0);
    assert_eq!(remap_from_hardware(50, 20, 80), 50);
    assert_eq!(remap_from_hardware(80, 20, 80), 100);
    assert_eq!(remap_from_hardware(10, 50, 50), 0);
    assert_eq!(remap_from_hardware(50, 50, 50), 100);
}

#[test]
fn calibration_curve_forward_and_reverse() {
    // Empty curve acts as identity.
    assert!((get_calibrated_value(42.0, &[], false) - 42.0).abs() < 1e-6);
    assert!((get_calibrated_value(42.0, &[], true) - 42.0).abs() < 1e-6);

    // Non-linear curve: (50, 25)
    let curve = [(50.0, 25.0)];
    assert!((get_calibrated_value(25.0, &curve, false) - 12.5).abs() < 1e-6);
    assert!((get_calibrated_value(50.0, &curve, false) - 25.0).abs() < 1e-6);
    assert!((get_calibrated_value(75.0, &curve, false) - 62.5).abs() < 1e-6);
    assert!((get_calibrated_value(25.0, &curve, true) - 50.0).abs() < 1e-6);
    assert!((get_calibrated_value(62.5, &curve, true) - 75.0).abs() < 1e-6);

    // Flat segment returns midpoint input on reverse.
    let flat = [(20.0, 50.0), (60.0, 50.0)];
    assert!((get_calibrated_value(50.0, &flat, true) - 40.0).abs() < 1e-6);

    // Lookup precedence: name < key < id, empty slice treated as None.
    let mut settings = AppSettings::default();
    let monitor = MonitorInfo {
        id: "DISPLAY\\CAL\\1".to_string(),
        key: "CAL_KEY".to_string(),
        name: "Cal Monitor".to_string(),
        ..Default::default()
    };
    assert_eq!(resolve_calibration_points(&settings, &monitor), None);

    settings
        .calibration_points
        .insert("Cal Monitor".to_string(), vec![(50.0, 20.0)]);
    assert_eq!(
        resolve_calibration_points(&settings, &monitor),
        Some([(50.0, 20.0)].as_slice())
    );

    settings
        .calibration_points
        .insert("CAL_KEY".to_string(), vec![(50.0, 30.0)]);
    assert_eq!(
        resolve_calibration_points(&settings, &monitor),
        Some([(50.0, 30.0)].as_slice())
    );

    settings
        .calibration_points
        .insert("DISPLAY\\CAL\\1".to_string(), vec![(50.0, 40.0)]);
    assert_eq!(
        resolve_calibration_points(&settings, &monitor),
        Some([(50.0, 40.0)].as_slice())
    );

    settings
        .calibration_points
        .insert("DISPLAY\\CAL\\1".to_string(), vec![]);
    assert_eq!(resolve_calibration_points(&settings, &monitor), None);
}

#[test]
fn extended_minimum_splits_hw_and_gamma() {
    assert_eq!(split_extended_minimum(0, 20), (0, 20));
    assert_eq!(split_extended_minimum(10, 20), (0, 60));
    assert_eq!(split_extended_minimum(20, 20), (0, 100));
    assert_eq!(split_extended_minimum(60, 20), (50, 100));
    assert_eq!(split_extended_minimum(100, 20), (100, 100));
}

#[test]
fn storage_paths_and_portable_detection() {
    let dir = temp_file("storage_dir");
    let paths = StoragePaths::new(&dir);
    assert!(!paths.is_portable());
    assert_eq!(paths.settings_file(), dir.join("settings.json"));
    assert_eq!(paths.known_displays_file(), dir.join("known-displays.json"));
    assert_eq!(paths.update_state_file(), dir.join("update-state.json"));
    assert_eq!(paths.sentinel_file(), dir.join("ddc-unstable.json"));
    assert_eq!(paths.updates_dir(), dir.join("updates"));
    assert_eq!(paths.logs_dir(), dir.join("logs"));
    assert_eq!(
        paths.log_file(),
        dir.join("logs").join("twinkle-tray-rs.log")
    );

    assert!(!StoragePaths::is_portable_exe_dir(&dir));
    paths.ensure_dirs().unwrap();
    assert!(paths.updates_dir().is_dir());
    assert!(paths.logs_dir().is_dir());

    fs::write(dir.join("portable"), b"").unwrap();
    assert!(StoragePaths::is_portable_exe_dir(&dir));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn transactional_file_saver_atomic_roundtrip() {
    let dir = temp_file("tx_saver");
    let target = dir.join("nested").join("config.json");

    TransactionalFileSaver::write_text(&target, "hello").unwrap();
    assert_eq!(TransactionalFileSaver::read_text(&target).unwrap(), "hello");

    let settings = AppSettings {
        panel_width: 390,
        language: "zh_Hans".to_string(),
        ..Default::default()
    };
    TransactionalFileSaver::write_object(&target, &settings).unwrap();
    let loaded: AppSettings = TransactionalFileSaver::read_object(&target).unwrap();
    assert_eq!(loaded, settings);

    // Ensure no leftover .tmp files remain after successful atomic rename.
    let entries: Vec<_> = fs::read_dir(target.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(entries, vec!["config.json".to_string()]);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn worker_config_and_new_protocol_messages_roundtrip() {
    let mut settings = AppSettings {
        disabled_ddc_displays: vec!["DEL_U2723QE".to_string()],
        ddc_power_off_value: 4,
        hide_closed_lid: true,
        ..Default::default()
    };
    settings
        .user_vcp_overrides
        .insert("LG_27GN950".to_string(), 0x13);

    let cfg = WorkerConfig::from_settings(&settings, true);
    assert_eq!(cfg.effective_power_off_value(), 4);
    assert!(cfg.is_ddc_disabled("any", "DEL_U2723QE"));
    assert!(!cfg.is_ddc_disabled("any", "LG_27GN950"));
    assert_eq!(cfg.vcp_override("any", "LG_27GN950"), Some(0x13));
    assert!(cfg.hide_closed_lid);
    assert!(cfg.lid_closed);

    // Out-of-range ddc_power_off_value defaults to 5.
    let bad_cfg = WorkerConfig {
        ddc_power_off_value: 99,
        ..Default::default()
    };
    assert_eq!(bad_cfg.effective_power_off_value(), 5);

    // Roundtrip Request::ApplyWorkerConfig and Request::ClearQuarantine.
    let reqs = vec![
        Request::ApplyWorkerConfig(cfg.clone()),
        Request::ClearQuarantine {
            monitor_id: "mon-2".to_string(),
        },
    ];
    for req in reqs {
        let line = encode_json_line(&req).unwrap();
        let decoded: Request = decode_json_line(&line).unwrap();
        assert_eq!(decoded, req);
    }

    // Legacy ApplyWorkerConfig without lid_closed deserializes with default false.
    let legacy_json = r#"{"apply_worker_config":{"disabled_ddc_displays":["A"],"user_vcp_overrides":{},"ddc_power_off_value":3,"hide_closed_lid":true}}"#;
    let decoded_legacy: Request = decode_json_line(legacy_json).unwrap();
    match decoded_legacy {
        Request::ApplyWorkerConfig(c) => {
            assert_eq!(c.disabled_ddc_displays, vec!["A"]);
            assert_eq!(c.ddc_power_off_value, 3);
            assert!(c.hide_closed_lid);
            assert!(!c.lid_closed);
        }
        other => panic!("unexpected: {other:?}"),
    }

    // WorkerMessage decodes both Response and Event JSON lines cleanly.
    let resp_line = encode_json_line(&Response::Ready).unwrap();
    let msg_resp: WorkerMessage = decode_json_line(&resp_line).unwrap();
    assert_eq!(msg_resp, WorkerMessage::Response(Response::Ready));

    let ev = Event::WorkerWarning {
        message: "quarantined mon-2".to_string(),
    };
    let ev_line = encode_json_line(&ev).unwrap();
    let msg_ev: WorkerMessage = decode_json_line(&ev_line).unwrap();
    assert_eq!(msg_ev, WorkerMessage::Event(ev));
}

#[test]
fn ddc_quarantine_persistence_lifecycle() {
    let dir = temp_file("quarantine_dir");
    let paths = StoragePaths::new(&dir);
    assert_eq!(paths.quarantine_file(), dir.join("ddc-quarantine.json"));

    let q = DdcQuarantine::new(paths.quarantine_file());
    assert!(q.load().is_empty());
    assert!(!q.contains("mon-2", "KEY2"));

    q.add("mon-2", "previous_run_crashed").unwrap();
    assert!(q.contains("mon-2", "KEY2"));
    assert_eq!(q.monitor_ids(), vec!["mon-2".to_string()]);

    // Duplicate add updates in place without duplicating entries.
    q.add("mon-2", "second_crash").unwrap();
    assert_eq!(q.load().len(), 1);
    assert_eq!(q.load()[0].operation, "second_crash");

    q.add("mon-3", "driver_hang").unwrap();
    assert_eq!(q.load().len(), 2);

    assert!(q.remove("mon-2").unwrap());
    assert!(!q.contains("mon-2", "KEY2"));
    assert!(q.contains("mon-3", "KEY3"));

    q.clear().unwrap();
    assert!(q.load().is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rotating_logger_writes_rotates_and_reads_tail() {
    let dir = temp_file("rot_log_dir");
    let log_path = dir.join("logs").join("twinkle-tray-rs.log");
    let logger = RotatingLogger::with_max_bytes(&log_path, 256);

    for i in 0..12 {
        logger.info("test", &format!("log entry number {i:02} with payload"));
    }

    let backup_path = dir.join("logs").join("twinkle-tray-rs.log.1");
    assert!(log_path.exists(), "active log file should exist");
    assert!(backup_path.exists(), "rotated .1 backup file should exist");

    let tail = logger.read_recent_lines(5);
    assert!(!tail.is_empty());
    assert!(tail.len() <= 5);
    assert!(tail.last().unwrap().contains("log entry number 11"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn calibration_fast_path_and_fallback_parity() {
    let sorted_bounded = [
        (0.0, 0.0),
        (10.0, 4.0),
        (25.0, 12.0),
        (40.0, 26.0),
        (55.0, 44.0),
        (70.0, 65.0),
        (85.0, 84.0),
        (100.0, 100.0),
    ];
    let unsorted_same = [
        (70.0, 65.0),
        (0.0, 0.0),
        (40.0, 26.0),
        (100.0, 100.0),
        (10.0, 4.0),
        (85.0, 84.0),
        (25.0, 12.0),
        (55.0, 44.0),
    ];
    let missing_endpoints = [
        (10.0, 4.0),
        (25.0, 12.0),
        (40.0, 26.0),
        (55.0, 44.0),
        (70.0, 65.0),
        (85.0, 84.0),
    ];

    for raw in [-10.0, 0.0, 5.0, 10.0, 33.5, 50.0, 77.25, 100.0, 120.0] {
        for reverse in [false, true] {
            let fast = get_calibrated_value(raw, &sorted_bounded, reverse);
            let from_unsorted = get_calibrated_value(raw, &unsorted_same, reverse);
            let from_missing = get_calibrated_value(raw, &missing_endpoints, reverse);
            assert!((fast - from_unsorted).abs() < 1e-9);
            assert!((fast - from_missing).abs() < 1e-9);
        }
    }

    // Empty slice identity curve (zero-allocation fast path)
    assert!((get_calibrated_value(42.5, &[], false) - 42.5).abs() < 1e-9);
    assert!((get_calibrated_value(42.5, &[], true) - 42.5).abs() < 1e-9);
    assert!((get_calibrated_value(-5.0, &[], false) - 0.0).abs() < 1e-9);
    assert!((get_calibrated_value(150.0, &[], true) - 100.0).abs() < 1e-9);
    assert!(get_calibrated_value(f64::NAN, &[], false).is_nan());
    assert!(get_calibrated_value(f64::NAN, &sorted_bounded, false).is_nan());

    // Out-of-range and non-finite control points use fallback normalization
    let dirty = [
        (f64::NAN, 10.0),
        (50.0, f64::INFINITY),
        (-20.0, -5.0),
        (50.0, 25.0),
        (120.0, 110.0),
    ];
    assert!((get_calibrated_value(50.0, &dirty, false) - 25.0).abs() < 1e-9);
    assert!((get_calibrated_value(25.0, &dirty, true) - 50.0).abs() < 1e-9);

    // Duplicate x (vertical segment) and equal y (flat segment in reverse mode)
    let vertical_and_flat = [
        (0.0, 0.0),
        (30.0, 20.0),
        (30.0, 60.0),
        (70.0, 60.0),
        (100.0, 100.0),
    ];
    // At x = 30.0, first matching segment is (0,0)-(30,20) -> 20.0
    assert!((get_calibrated_value(30.0, &vertical_and_flat, false) - 20.0).abs() < 1e-9);
    // Flat y = 60.0 segment from x=30..70 returns midpoint 50.0 in reverse mode
    assert!((get_calibrated_value(60.0, &vertical_and_flat, true) - 50.0).abs() < 1e-9);
}

#[test]
fn settings_new_scheduling_fields_default_on_legacy_json() {
    let legacy_json = r#"{"panel_width": 360, "check_time_at_startup": false}"#;
    let parsed: AppSettings = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(parsed.panel_width, 360);
    assert!(!parsed.check_time_at_startup);
    assert_eq!(
        parsed.adjustment_time_speed,
        tt_core::ScheduleTransitionSpeed::Medium
    );
    assert!(!parsed.adjustment_time_animate);
    assert_eq!(parsed.wake_catchup_window_minutes, 120);
    assert_eq!(
        parsed.automation_priority,
        tt_core::AutomationPriority::LightSensorWithScheduleFallback
    );
}

#[test]
fn display_order_sorting_fallback_unknown_and_duplicates() {
    let mk = |id: &str, key: &str| MonitorInfo {
        id: id.to_string(),
        key: key.to_string(),
        name: key.to_string(),
        ..MonitorInfo::default()
    };

    let mut monitors = vec![
        mk("ID_A", "KEY_A"),
        mk("ID_B", "KEY_B"),
        mk("ID_UNKNOWN_1", "KEY_UNKNOWN_1"),
        mk("ID_C", "KEY_C"),
        mk("ID_UNKNOWN_2", "KEY_UNKNOWN_2"),
    ];

    // Saved order uses KEY_C, fallback ID_B, duplicate KEY_C, then KEY_A.
    let order = vec![
        "KEY_C".to_string(),
        "ID_B".to_string(),
        "KEY_C".to_string(),
        "KEY_A".to_string(),
    ];

    tt_core::sort_monitors_by_display_order(&mut monitors, &order);

    let ids: Vec<&str> = monitors.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["ID_C", "ID_B", "ID_A", "ID_UNKNOWN_1", "ID_UNKNOWN_2"]
    );
}

#[test]
fn display_order_prefers_key_over_id_and_handles_duplicate_monitor_keys() {
    let mk = |id: &str, key: &str| MonitorInfo {
        id: id.to_string(),
        key: key.to_string(),
        ..MonitorInfo::default()
    };

    let mut monitors = vec![
        mk("ID_1", "SHARED_KEY"),
        mk("ID_2", "SHARED_KEY"),
        mk("ID_3", "KEY_3"),
    ];
    let order = vec!["KEY_3".to_string(), "SHARED_KEY".to_string()];
    tt_core::sort_monitors_by_display_order(&mut monitors, &order);
    let ids: Vec<&str> = monitors.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["ID_3", "ID_1", "ID_2"]);

    // When both ID and key appear in display_order, key takes precedence.
    let mut monitors2 = vec![mk("ID_A", "KEY_A"), mk("ID_B", "KEY_B")];
    let order2 = vec!["ID_A".to_string(), "KEY_B".to_string(), "KEY_A".to_string()];
    tt_core::sort_monitors_by_display_order(&mut monitors2, &order2);
    let ids2: Vec<&str> = monitors2.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids2, vec!["ID_B", "ID_A"]);
}

#[test]
fn update_display_order_preserves_disconnected_monitors() {
    let mk = |id: &str, key: &str| MonitorInfo {
        id: id.to_string(),
        key: key.to_string(),
        ..MonitorInfo::default()
    };

    // Previously saved order includes a dock monitor that is currently unplugged.
    let existing = vec![
        "KEY_M1".to_string(),
        "KEY_DOCK".to_string(),
        "KEY_M2".to_string(),
        "KEY_DOCK".to_string(), // duplicate entry should be deduplicated
    ];
    // User swaps M1 and M2 while DOCK is disconnected, and M3 is newly attached.
    let connected = vec![
        mk("ID_M2", "KEY_M2"),
        mk("ID_M1", "KEY_M1"),
        mk("ID_M3", "KEY_M3"),
    ];

    let updated = tt_core::update_display_order_preserving_disconnected(&existing, &connected);
    assert_eq!(
        updated,
        vec![
            "KEY_M2".to_string(),
            "KEY_DOCK".to_string(),
            "KEY_M1".to_string(),
            "KEY_M3".to_string(),
        ]
    );

    // When DOCK reconnects later, sorting restores M2 -> DOCK -> M1 -> M3.
    let mut reconnected = vec![
        mk("ID_M3", "KEY_M3"),
        mk("ID_M1", "KEY_M1"),
        mk("ID_DOCK", "KEY_DOCK"),
        mk("ID_M2", "KEY_M2"),
    ];
    tt_core::sort_monitors_by_display_order(&mut reconnected, &updated);
    let keys: Vec<&str> = reconnected.iter().map(|m| m.key.as_str()).collect();
    assert_eq!(keys, vec!["KEY_M2", "KEY_DOCK", "KEY_M1", "KEY_M3"]);
}

#[test]
fn load_settings_checked_first_run_corrupt_backup_collisions_and_write_errors() {
    let dir = temp_file("checked_settings_dir");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.json");

    // 1. Clean first-run defaults on NotFound (no warning, no backup created).
    let first = tt_core::load_settings_checked(&path);
    assert_eq!(first.settings, AppSettings::default());
    assert_eq!(first.status, tt_core::SettingsLoadStatus::DefaultFirstRun);
    assert!(first.warning_message().is_none());
    assert!(!first.should_block_overwrite());

    // 2. Partial JSON deserializes cleanly as Loaded.
    fs::write(&path, r#"{"theme":"dark","scroll_amount":5}"#).unwrap();
    let partial = tt_core::load_settings_checked(&path);
    assert_eq!(partial.status, tt_core::SettingsLoadStatus::Loaded);
    assert_eq!(partial.settings.theme, ThemeMode::Dark);
    assert_eq!(partial.settings.scroll_amount, 5);
    assert!(partial.warning_message().is_none());

    // 3. Corrupt JSON creates a timestamped sibling backup and returns defaults + warning.
    let corrupt_payload_1 = "{broken json payload #1";
    fs::write(&path, corrupt_payload_1).unwrap();
    let recovered1 = tt_core::load_settings_checked(&path);
    assert_eq!(recovered1.settings, AppSettings::default());
    assert!(!recovered1.should_block_overwrite());
    assert!(recovered1.warning_message().is_some());
    let backup1 = match recovered1.status {
        tt_core::SettingsLoadStatus::RecoveredFromCorrupt { backup_path, .. } => backup_path,
        other => panic!("expected RecoveredFromCorrupt, got {other:?}"),
    };
    assert!(backup1.exists());
    assert_eq!(fs::read_to_string(&backup1).unwrap(), corrupt_payload_1);

    // 4. Second corrupt load within the same second appends counter suffix and never overwrites backup1.
    let corrupt_payload_2 = "{broken json payload #2";
    fs::write(&path, corrupt_payload_2).unwrap();
    let recovered2 = tt_core::load_settings_checked(&path);
    let backup2 = match recovered2.status {
        tt_core::SettingsLoadStatus::RecoveredFromCorrupt { backup_path, .. } => backup_path,
        other => panic!("expected RecoveredFromCorrupt, got {other:?}"),
    };
    assert_ne!(backup1, backup2);
    assert_eq!(fs::read_to_string(&backup1).unwrap(), corrupt_payload_1);
    assert_eq!(fs::read_to_string(&backup2).unwrap(), corrupt_payload_2);

    // 5. Write-error propagation: saving to a path where target is an existing directory fails with Err.
    let dir_target = dir.join("not_a_file");
    fs::create_dir_all(&dir_target).unwrap();
    assert!(save_settings(&dir_target, &AppSettings::default()).is_err());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn effective_level_and_anchored_linked_deltas() {
    let mut m1 = MonitorInfo::mock_monitors()[0].clone();
    m1.id = "mon1".into();
    m1.key = "k1".into();
    m1.brightness = 30;
    m1.is_hdr = false;
    m1.disabled = false;

    let mut m2 = MonitorInfo::mock_monitors()[1].clone();
    m2.id = "mon2".into();
    m2.key = "k2".into();
    m2.brightness = 70;
    m2.is_hdr = true;
    m2.sdr_white_level_nits = Some(percent_to_sdr_nits(50));
    m2.disabled = false;

    let mut m3 = m1.clone();
    m3.id = "mon3".into();
    m3.key = "k3".into();
    m3.brightness = 90;
    m3.disabled = true;

    let mut m4 = m1.clone();
    m4.id = "mon4".into();
    m4.key = "k4".into();
    m4.brightness = 80;
    m4.disabled = false;

    let mut settings = AppSettings::default();
    settings.hidden_displays.push("k4".into());

    // Without sdr_as_main_slider, effective_level uses monitor.brightness.
    assert_eq!(effective_level(&m1, &settings), 30);
    assert_eq!(effective_level(&m2, &settings), 70);

    // Dragging secondary monitor m2 (+10) with linked=true anchors to m2 (70 -> 80), not m1 (30).
    let monitors = vec![m1.clone(), m2.clone(), m3.clone(), m4.clone()];
    let anchored = apply_linked_delta_with_anchor(&monitors, &settings, 10, true, Some("mon2"));
    assert_eq!(
        anchored,
        vec![("mon1".to_string(), 80), ("mon2".to_string(), 80)]
    );

    // With sdr_as_main_slider enabled for m2, effective_level uses sdr_white_level_nits (50%).
    settings.sdr_as_main_slider.push("k2".into());
    assert_eq!(effective_level(&m2, &settings), 50);
    let anchored_sdr = apply_linked_delta_with_anchor(&monitors, &settings, 15, true, Some("mon2"));
    assert_eq!(
        anchored_sdr,
        vec![("mon1".to_string(), 65), ("mon2".to_string(), 65)]
    );

    // When sdr_white_level_nits is None on an HDR sdr_as_main_slider monitor, fall back to brightness.
    let mut m2_no_nits = m2.clone();
    m2_no_nits.sdr_white_level_nits = None;
    assert_eq!(effective_level(&m2_no_nits, &settings), 70);

    // When anchor is hidden or disabled, fall back safely to visible[0] (m1 = 30).
    let hidden_anchor =
        apply_linked_delta_with_anchor(&monitors, &settings, 10, true, Some("mon4"));
    assert_eq!(
        hidden_anchor,
        vec![("mon1".to_string(), 40), ("mon2".to_string(), 40)]
    );
    let disabled_anchor =
        apply_linked_delta_with_anchor(&monitors, &settings, 10, true, Some("mon3"));
    assert_eq!(
        disabled_anchor,
        vec![("mon1".to_string(), 40), ("mon2".to_string(), 40)]
    );

    // Unlinked multi-monitor deltas preserve per-monitor offsets and use effective_level.
    let unlinked = apply_linked_delta_with_settings(&monitors, &settings, -10, false);
    assert_eq!(
        unlinked,
        vec![("mon1".to_string(), 20), ("mon2".to_string(), 40)]
    );
}

#[test]
fn settings_wave2_defaults_and_legacy_display_order_migration() {
    let defaults = AppSettings::default();
    assert_eq!(
        defaults.taskbar_scroll_mode,
        tt_core::TaskbarScrollMode::TrayIconOnly
    );
    assert!(!defaults.invert_scroll);
    assert_eq!(
        defaults.tray_middle_click_action,
        tt_core::TrayMiddleClickAction::None
    );
    assert!(defaults.sort_by_windows_layout);

    // Fresh / legacy config without display_order keeps sort_by_windows_layout = true.
    let empty_cfg = tt_core::parse_settings_json(r#"{"scroll_amount":4}"#).unwrap();
    assert!(empty_cfg.sort_by_windows_layout);
    assert_eq!(
        empty_cfg.taskbar_scroll_mode,
        tt_core::TaskbarScrollMode::TrayIconOnly
    );
    assert!(!empty_cfg.invert_scroll);
    assert_eq!(
        empty_cfg.tray_middle_click_action,
        tt_core::TrayMiddleClickAction::None
    );

    // Legacy config with non-empty display_order and omitted sort_by_windows_layout migrates to false.
    let legacy_custom =
        tt_core::parse_settings_json(r#"{"display_order":["MON_B","MON_A"]}"#).unwrap();
    assert!(!legacy_custom.sort_by_windows_layout);
    assert_eq!(legacy_custom.display_order, vec!["MON_B", "MON_A"]);

    // Explicit sort_by_windows_layout: true is respected even when display_order is non-empty.
    let explicit_true = tt_core::parse_settings_json(
        r#"{"display_order":["MON_B","MON_A"],"sort_by_windows_layout":true,"taskbar_scroll_mode":"full_taskbar","invert_scroll":true,"tray_middle_click_action":"sleep_displays"}"#,
    )
    .unwrap();
    assert!(explicit_true.sort_by_windows_layout);
    assert_eq!(
        explicit_true.taskbar_scroll_mode,
        tt_core::TaskbarScrollMode::FullTaskbar
    );
    assert!(explicit_true.invert_scroll);
    assert_eq!(
        explicit_true.tray_middle_click_action,
        tt_core::TrayMiddleClickAction::SleepDisplays
    );

    // Verify file-based load_settings_checked applies the same migration.
    let dir = temp_file("wave2_migration_dir");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.json");
    fs::write(&path, r#"{"display_order":["K1","K2"]}"#).unwrap();
    let loaded = tt_core::load_settings_checked(&path);
    assert_eq!(loaded.status, tt_core::SettingsLoadStatus::Loaded);
    assert!(!loaded.settings.sort_by_windows_layout);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn spatial_sorting_handles_negative_coords_mirrored_ties_and_missing_coords() {
    let mk = |key: &str, x: Option<i32>, y: Option<i32>| MonitorInfo {
        id: format!("ID_{key}"),
        key: key.to_string(),
        position_x: x,
        position_y: y,
        ..MonitorInfo::default()
    };

    let mut monitors = vec![
        mk("NO_POS_1", None, None),
        mk("RIGHT", Some(1920), Some(0)),
        mk("MIRROR_A", Some(0), Some(0)),
        mk("LEFT_LOWER", Some(-1920), Some(200)),
        mk("PARTIAL_POS", Some(100), None),
        mk("LEFT_UPPER", Some(-1920), Some(-100)),
        mk("MIRROR_B", Some(0), Some(0)),
        mk("NO_POS_2", None, None),
    ];

    tt_core::sort_monitors_by_spatial_position(&mut monitors);
    let keys: Vec<&str> = monitors.iter().map(|m| m.key.as_str()).collect();
    assert_eq!(
        keys,
        vec![
            "LEFT_UPPER",
            "LEFT_LOWER",
            "MIRROR_A",
            "MIRROR_B",
            "RIGHT",
            "NO_POS_1",
            "PARTIAL_POS",
            "NO_POS_2",
        ]
    );

    // sort_monitors_for_settings respects display_order when sort_by_windows_layout is false.
    let order = vec!["RIGHT".to_string(), "LEFT_UPPER".to_string()];
    tt_core::sort_monitors_for_settings(&mut monitors, false, &order);
    assert_eq!(monitors[0].key, "RIGHT");
    assert_eq!(monitors[1].key, "LEFT_UPPER");

    // Re-enabling spatial sort restores physical layout order.
    tt_core::sort_monitors_for_settings(&mut monitors, true, &order);
    assert_eq!(monitors[0].key, "LEFT_UPPER");
    assert_eq!(monitors[1].key, "LEFT_LOWER");
}

#[test]
fn drag_reorder_index_transitions_and_move_monitor() {
    let mk = |key: &str| MonitorInfo {
        id: format!("ID_{key}"),
        key: key.to_string(),
        ..MonitorInfo::default()
    };

    // Moving item 0 down to slot 3 (after index 2) -> target index 2.
    assert_eq!(tt_core::drag_slot_to_target_index(4, 0, 3), Some(2));
    // Dropping item 1 onto slot 1 or 2 is a no-op.
    assert_eq!(tt_core::drag_slot_to_target_index(4, 1, 1), None);
    assert_eq!(tt_core::drag_slot_to_target_index(4, 1, 2), None);
    // Moving item 3 up to slot 0 -> target index 0.
    assert_eq!(tt_core::drag_slot_to_target_index(4, 3, 0), Some(0));

    let mut monitors = vec![mk("A"), mk("B"), mk("C"), mk("D")];
    assert!(tt_core::move_monitor_to_index(&mut monitors, 0, 2));
    let keys: Vec<&str> = monitors.iter().map(|m| m.key.as_str()).collect();
    assert_eq!(keys, vec!["B", "C", "A", "D"]);

    assert!(!tt_core::move_monitor_to_index(&mut monitors, 1, 1));
    assert!(!tt_core::move_monitor_to_index(&mut monitors, 9, 0));
}

#[test]
fn sentinel_reuses_persistent_slot_file_and_supports_diagnostic_reads() {
    let path = temp_file("ddc-unstable-reuse.json");
    let sentinel = DdcSentinel::new(&path);
    let monitor_id = r"\\?\DISPLAY#DELA1C2#4&1a2b3c4d&0&UID12345";

    {
        let _g = sentinel.guard(monitor_id, "set_brightness").unwrap();
        // A second DdcSentinel instance must be able to read active state while the handle is open.
        let reader = DdcSentinel::new(&path);
        let active = reader
            .was_previous_run_unstable()
            .expect("reader sees active guard");
        assert_eq!(active.monitor_id, monitor_id);
        assert_eq!(active.operation, "set_brightness");
    }

    // Slot file remains on disk marked inactive (no delete/recreate churn).
    let slot_files_after_first: Vec<_> = std::fs::read_dir(sentinel.slot_dir())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(slot_files_after_first.len(), 1);
    let inactive_raw = std::fs::read_to_string(&slot_files_after_first[0]).unwrap();
    let inactive_state: tt_core::SentinelState = serde_json::from_str(&inactive_raw).unwrap();
    assert!(!inactive_state.active);
    assert!(sentinel.was_previous_run_unstable().is_none());

    // Repeated guards reuse the exact same slot file without creating extra files.
    for _ in 0..5 {
        let g = sentinel.guard(monitor_id, "set_vcp").unwrap();
        g.finish().unwrap();
    }
    let slot_files_after_repeat: Vec<_> = std::fs::read_dir(sentinel.slot_dir())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(slot_files_after_repeat, slot_files_after_first);
}

#[test]
fn sentinel_tracks_multiple_active_monitors_and_reads_legacy_files() {
    let path = temp_file("ddc-unstable-multi.json");
    let sentinel = DdcSentinel::new(&path);

    // Leak a guard on MON1 (simulating crash) while MON2 finishes cleanly.
    let leaked = sentinel.guard("DISPLAY\\MON1", "probe_ddc").unwrap();
    {
        let clean = sentinel.guard("DISPLAY\\MON2", "set_brightness").unwrap();
        let active_both = sentinel.active_previous_run_states();
        assert_eq!(active_both.len(), 2);
        clean.finish().unwrap();
    }
    std::mem::forget(leaked);

    let fresh_reader = DdcSentinel::new(&path);
    let active = fresh_reader.active_previous_run_states();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].monitor_id, "DISPLAY\\MON1");
    assert_eq!(
        fresh_reader.was_previous_run_unstable().unwrap().monitor_id,
        "DISPLAY\\MON1"
    );

    fresh_reader.clear().unwrap();
    assert!(fresh_reader.active_previous_run_states().is_empty());

    // Legacy single-object sentinel file remains readable.
    let legacy = tt_core::SentinelState {
        active: true,
        monitor_id: "DISPLAY\\LEGACY".to_string(),
        operation: "GetMonitorBrightness".to_string(),
        timestamp_epoch_ms: 12345,
    };
    std::fs::write(&path, serde_json::to_string(&legacy).unwrap()).unwrap();
    let from_legacy = fresh_reader.active_previous_run_states();
    assert_eq!(from_legacy.len(), 1);
    assert_eq!(from_legacy[0].monitor_id, "DISPLAY\\LEGACY");
    fresh_reader.clear().unwrap();
    assert!(!path.exists());
}

#[test]
fn monitor_info_ddc_quarantined_defaults_false_and_roundtrips() {
    let legacy_json = r#"{"id":"M1","name":"Test"}"#;
    let parsed: MonitorInfo = serde_json::from_str(legacy_json).unwrap();
    assert!(!parsed.ddc_quarantined);

    let q = MonitorInfo {
        id: "M2".to_string(),
        ddc_quarantined: true,
        ..MonitorInfo::default()
    };
    let rt: MonitorInfo = serde_json::from_str(&serde_json::to_string(&q).unwrap()).unwrap();
    assert!(rt.ddc_quarantined);
}

#[test]
fn brightness_updated_channel_defaults_to_hardware_for_legacy_json() {
    let legacy = r#"{"brightness_updated":{"id":"M1","value":55,"raw":55}}"#;
    let decoded: Response = decode_json_line(legacy).unwrap();
    assert_eq!(
        decoded,
        Response::BrightnessUpdated {
            id: "M1".to_string(),
            value: 55,
            raw: 55,
            channel: tt_core::BrightnessChannel::Hardware,
        }
    );
}

#[test]
fn unified_brightness_codec_roundtrip_extended_minimum_remap_and_calibration() {
    let mut m = MonitorInfo {
        id: "M1".to_string(),
        key: "KEY1".to_string(),
        ..Default::default()
    };
    let mut settings = AppSettings::default();
    settings.extend_minimum_displays.push("KEY1".to_string());
    settings
        .extend_minimum_breakpoints
        .insert("KEY1".to_string(), 30);

    // Pure extended minimum: 0%, below bp (15%), at bp (30%), above bp (65%), 100%
    for ui in [0u8, 15, 30, 65, 100] {
        let (hw, gamma) = tt_core::ui_to_hardware_targets(&settings, &m, ui);
        let recovered = tt_core::hardware_to_ui_brightness(&settings, &m, hw, gamma);
        assert_eq!(
            recovered, ui,
            "extended-minimum roundtrip failed for ui={ui} (hw={hw}, gamma={gamma:?})"
        );
    }

    // Specific example from spec: 15% with 30% breakpoint -> hw=0, gamma=60 -> recovers 15%
    assert_eq!(
        tt_core::ui_to_hardware_targets(&settings, &m, 15),
        (0, Some(60))
    );
    assert_eq!(
        tt_core::hardware_to_ui_brightness(&settings, &m, 0, Some(60)),
        15
    );

    // Combined calibration + extended minimum + hardware remap
    settings.remaps.insert("KEY1".to_string(), (20, 80));
    settings
        .calibration_points
        .insert("KEY1".to_string(), vec![(50.0, 30.0)]);
    m.brightness = 50;
    for ui in [0u8, 25, 50, 75, 100] {
        let (hw, gamma) = tt_core::ui_to_hardware_targets(&settings, &m, ui);
        let recovered = tt_core::hardware_to_ui_brightness(&settings, &m, hw, gamma);
        assert!(
            recovered.abs_diff(ui) <= 1,
            "combined roundtrip drifted for ui={ui}: hw={hw}, gamma={gamma:?}, recovered={recovered}"
        );
    }
}

#[test]
fn effective_level_and_linked_delta_include_ddc_disabled_gamma_and_sdr_monitors() {
    let mut settings = AppSettings::default();
    let m_gamma = MonitorInfo {
        id: "mon-gamma".to_string(),
        key: "key-gamma".to_string(),
        disabled: true,
        is_hdr: false,
        brightness: 100,
        gamma_brightness: Some(60),
        ..Default::default()
    };
    let m_sdr = MonitorInfo {
        id: "mon-sdr".to_string(),
        key: "key-sdr".to_string(),
        disabled: true,
        is_hdr: true,
        brightness: 100,
        sdr_white_level_nits: Some(tt_core::percent_to_sdr_nits(40)),
        ..Default::default()
    };
    let m_disabled_plain = MonitorInfo {
        id: "mon-dead".to_string(),
        key: "key-dead".to_string(),
        disabled: true,
        brightness: 50,
        ..Default::default()
    };

    settings.gamma_as_main_slider.push("key-gamma".to_string());
    settings.sdr_as_main_slider.push("key-sdr".to_string());

    assert_eq!(effective_level(&m_gamma, &settings), 60);
    assert_eq!(effective_level(&m_sdr, &settings), 40);
    assert!(tt_core::is_visible_brightness_monitor(&m_gamma, &settings));
    assert!(tt_core::is_visible_brightness_monitor(&m_sdr, &settings));
    assert!(!tt_core::is_visible_brightness_monitor(
        &m_disabled_plain,
        &settings
    ));
    assert_eq!(
        tt_core::average_tray_brightness(
            &[m_gamma.clone(), m_sdr.clone(), m_disabled_plain.clone()],
            &settings
        ),
        Some(50)
    );

    let unlinked = apply_linked_delta_with_anchor(
        &[m_gamma.clone(), m_sdr.clone(), m_disabled_plain.clone()],
        &settings,
        10,
        false,
        None,
    );
    assert_eq!(
        unlinked,
        vec![("mon-gamma".to_string(), 70), ("mon-sdr".to_string(), 50)]
    );

    let linked = apply_linked_delta_with_anchor(
        &[m_gamma, m_sdr, m_disabled_plain],
        &settings,
        -10,
        true,
        Some("mon-gamma"),
    );
    assert_eq!(
        linked,
        vec![("mon-gamma".to_string(), 50), ("mon-sdr".to_string(), 50)]
    );
}

#[test]
fn settings_wave3_power_sync_and_auto_apply_defaults_and_roundtrip() {
    let defaults = AppSettings::default();
    assert!(!defaults.check_current_values);
    assert!(!defaults.apply_brightness_at_startup);
    assert!(defaults.auto_apply_brightness);
    assert!(defaults.skip_auto_apply_displays.is_empty());
    assert!(!defaults.ac_brightness_profile_enabled);
    assert_eq!(defaults.ac_brightness_level, 80);
    assert!(!defaults.battery_brightness_profile_enabled);
    assert_eq!(defaults.battery_brightness_level, 40);

    // Legacy JSON without new fields loads with backward-compatible defaults.
    let legacy = tt_core::parse_settings_json(r#"{"panel_width":400}"#).unwrap();
    assert!(!legacy.check_current_values);
    assert!(!legacy.apply_brightness_at_startup);
    assert!(legacy.auto_apply_brightness);
    assert!(legacy.skip_auto_apply_displays.is_empty());
    assert!(!legacy.ac_brightness_profile_enabled);
    assert_eq!(legacy.ac_brightness_level, 80);
    assert!(!legacy.battery_brightness_profile_enabled);
    assert_eq!(legacy.battery_brightness_level, 40);

    // Round-trip customized values and WorkerConfig secondary feature flags.
    let custom = AppSettings {
        check_current_values: true,
        apply_brightness_at_startup: true,
        auto_apply_brightness: false,
        skip_auto_apply_displays: vec!["MON_KEY_1".to_string()],
        ac_brightness_profile_enabled: true,
        ac_brightness_level: 90,
        battery_brightness_profile_enabled: true,
        battery_brightness_level: 35,
        enable_contrast: false,
        enable_volume: true,
        enable_input_switch: false,
        enable_power: false,
        ..Default::default()
    };

    let json = serde_json::to_string(&custom).unwrap();
    let parsed: AppSettings = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed, custom);

    let wcfg = WorkerConfig::from_settings(&custom, false);
    assert!(!wcfg.enable_contrast);
    assert!(wcfg.enable_volume);
    assert!(!wcfg.enable_input_switch);
    assert!(!wcfg.enable_power);
}
