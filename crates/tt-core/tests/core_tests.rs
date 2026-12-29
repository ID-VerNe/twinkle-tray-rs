use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use tt_core::{
    apply_linked_delta, apply_set_all, clamp_percent, decode_json_line, encode_json_line,
    lerp_step, load_settings, percent_to_raw, raw_to_percent, raw_to_percent_range, save_settings,
    AppSettings, BackdropMode, DdcSentinel, Event, MonitorInfo, MonitorType, Request, Response,
    ThemeMode,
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
        },
        Response::Error {
            code: "ddc_failed".to_string(),
            message: "timeout".to_string(),
        },
    ];
    for resp in resps {
        let line = encode_json_line(&resp).unwrap();
        assert!(line.ends_with('\n'));
        let decoded: Response = decode_json_line(&line).unwrap();
        assert_eq!(decoded, resp);
    }

    let events = vec![
        Event::DisplayChanged,
        Event::MonitorUpdated(monitors[0].clone()),
        Event::WorkerWarning {
            message: "fallback".to_string(),
        },
    ];
    for ev in events {
        let line = encode_json_line(&ev).unwrap();
        let decoded: Event = decode_json_line(&line).unwrap();
        assert_eq!(decoded, ev);
    }
}

#[test]
fn settings_defaults_and_roundtrip() {
    let defaults = AppSettings::default();
    assert_eq!(defaults.theme, ThemeMode::System);
    assert_eq!(defaults.backdrop, BackdropMode::Mica);
    assert!(!defaults.linked_levels);
    assert!(defaults.check_time_at_startup);
    assert_eq!(defaults.panel_width, 356);
    assert!(!defaults.use_acrylic);
    assert!(defaults.show_percentage);
    assert!(!defaults.hide_closed_lid);
    assert_eq!(defaults.poll_interval_ms, 500);
    assert_eq!(defaults.overlay_timeout_ms, 3000);
    assert_eq!(defaults.scroll_amount, 2);
    assert_eq!(defaults.hotkey_percent, 10);
    assert!(!defaults.use_mock_monitors);

    let path = temp_file("settings.json");
    assert_eq!(load_settings(&path), defaults);

    let custom = AppSettings {
        theme: ThemeMode::Dark,
        backdrop: BackdropMode::Acrylic,
        linked_levels: true,
        use_acrylic: true,
        show_percentage: false,
        panel_width: 380,
        overlay_timeout_ms: 2500,
        ..AppSettings::default()
    };
    save_settings(&path, &custom).unwrap();
    assert_eq!(load_settings(&path), custom);

    fs::write(&path, "{not valid json").unwrap();
    assert_eq!(load_settings(&path), defaults);

    fs::write(&path, r#"{"theme":"light"}"#).unwrap();
    let partial = load_settings(&path);
    assert_eq!(partial.theme, ThemeMode::Light);
    assert_eq!(partial.panel_width, 356);
    assert!(partial.show_percentage);

    let _ = fs::remove_file(&path);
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

    assert_eq!(clamp_percent(-10), 0);
    assert_eq!(clamp_percent(42), 42);
    assert_eq!(clamp_percent(140), 100);
}

#[test]
fn linked_brightness_and_set_all() {
    let monitors = vec![
        MonitorInfo {
            id: "laptop".to_string(),
            brightness: 0,
            disabled: true,
            monitor_type: MonitorType::Wmi,
            ..Default::default()
        },
        MonitorInfo {
            id: "left".to_string(),
            brightness: 80,
            ..Default::default()
        },
        MonitorInfo {
            id: "right".to_string(),
            brightness: 60,
            ..Default::default()
        },
    ];

    // Disabled laptop never supplies reference level or receives writes.
    assert_eq!(
        apply_linked_delta(&monitors, 2, true),
        vec![("left".to_string(), 82), ("right".to_string(), 82)]
    );

    // Unlinked shifts each enabled monitor independently.
    assert_eq!(
        apply_linked_delta(&monitors, 5, false),
        vec![("left".to_string(), 85), ("right".to_string(), 65)]
    );

    // Set-all clamps and skips disabled displays.
    assert_eq!(
        apply_set_all(&monitors, 120),
        vec![("left".to_string(), 100), ("right".to_string(), 100)]
    );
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

    sentinel.begin("DISPLAY\\A", "GetMonitorBrightness").unwrap();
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
