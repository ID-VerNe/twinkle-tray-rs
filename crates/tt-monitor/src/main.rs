mod backend;
#[cfg(windows)]
mod win_display;
#[cfg(windows)]
mod wmi;

use std::io::{self, BufRead, Write};

use backend::{MockBackend, MonitorBackend};
use tt_core::{decode_json_line, encode_json_line, Request, Response};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CliMode {
    Worker,
    Probe,
}

#[derive(Debug, Clone, Copy)]
struct CliOptions {
    mode: CliMode,
    mock: bool,
}

fn parse_args() -> CliOptions {
    let mut mode = CliMode::Worker;
    let mut mock = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--probe" => mode = CliMode::Probe,
            "--worker" => mode = CliMode::Worker,
            "--mock" => mock = true,
            _ => {}
        }
    }
    CliOptions { mode, mock }
}

fn build_backend(mock: bool) -> Box<dyn MonitorBackend> {
    if mock {
        return Box::new(MockBackend::new());
    }
    #[cfg(windows)]
    {
        let wb = win_display::WindowsBackend::new();
        if let Some(prev) = wb.check_previous_sentinel() {
            eprintln!(
                "tt-monitor: previous run exited unexpectedly during '{}' on '{}'",
                prev.operation, prev.monitor_id
            );
        }
        Box::new(wb)
    }
    #[cfg(not(windows))]
    {
        Box::new(MockBackend::new())
    }
}

fn write_response(out: &mut impl Write, resp: &Response) -> io::Result<()> {
    let line = encode_json_line(resp).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    out.write_all(line.as_bytes())?;
    out.flush()
}

fn err_resp(err: backend::BackendError) -> Response {
    Response::Error {
        code: err.code.to_string(),
        message: err.message,
    }
}

fn handle_request(backend: &mut dyn MonitorBackend, req: Request) -> (Response, bool) {
    match req {
        Request::Ping => (Response::Pong, false),
        Request::Enumerate {
            include_capabilities,
        } => (
            Response::Monitors(backend.enumerate(include_capabilities)),
            false,
        ),
        Request::RefreshAll => (Response::Monitors(backend.enumerate(true)), false),
        Request::SetBrightness { id, value } => match backend.set_brightness(&id, value) {
            Ok((val, raw)) => (
                Response::BrightnessUpdated {
                    id,
                    value: val,
                    raw,
                },
                false,
            ),
            Err(err) => (err_resp(err), false),
        },
        Request::SetContrast { id, value } => match backend.set_contrast(&id, value) {
            Ok((_, raw)) => (
                Response::FeatureUpdated {
                    id,
                    code: 0x12,
                    value: raw,
                    max: 100,
                },
                false,
            ),
            Err(err) => (err_resp(err), false),
        },
        Request::SetVolume { id, value } => match backend.set_volume(&id, value) {
            Ok((_, raw, max)) => (
                Response::FeatureUpdated {
                    id,
                    code: 0x62,
                    value: raw,
                    max,
                },
                false,
            ),
            Err(err) => (err_resp(err), false),
        },
        Request::SetMute { id, muted } => match backend.set_mute(&id, muted) {
            Ok(raw) => (
                Response::FeatureUpdated {
                    id,
                    code: 0x8D,
                    value: raw,
                    max: 2,
                },
                false,
            ),
            Err(err) => (err_resp(err), false),
        },
        Request::SetInput { id, code } => match backend.set_input(&id, code) {
            Ok(raw) => (
                Response::FeatureUpdated {
                    id,
                    code: 0x60,
                    value: raw,
                    max: 0xFF,
                },
                false,
            ),
            Err(err) => (err_resp(err), false),
        },
        Request::SetPower { id, on } => match backend.set_power(&id, on) {
            Ok(raw) => (
                Response::FeatureUpdated {
                    id,
                    code: 0xD6,
                    value: raw,
                    max: 5,
                },
                false,
            ),
            Err(err) => (err_resp(err), false),
        },
        Request::SetSdrWhiteLevel { id, percent } => {
            match backend.set_sdr_white_level(&id, percent) {
                Ok((val, nits)) => (
                    Response::BrightnessUpdated {
                        id,
                        value: val,
                        raw: nits,
                    },
                    false,
                ),
                Err(err) => (err_resp(err), false),
            }
        }
        Request::SetGammaBrightness { id, percent } => {
            match backend.set_gamma_brightness(&id, percent) {
                Ok((val, raw)) => (
                    Response::BrightnessUpdated {
                        id,
                        value: val,
                        raw,
                    },
                    false,
                ),
                Err(err) => (err_resp(err), false),
            }
        }
        Request::GetVcpFeature { id, code } => match backend.get_vcp_feature(&id, code) {
            Ok((val, max)) => (
                Response::FeatureUpdated {
                    id,
                    code,
                    value: val,
                    max,
                },
                false,
            ),
            Err(err) => (err_resp(err), false),
        },
        Request::SetVcpFeature { id, code, value } => {
            match backend.set_vcp_feature(&id, code, value) {
                Ok((val, max)) => (
                    Response::FeatureUpdated {
                        id,
                        code,
                        value: val,
                        max,
                    },
                    false,
                ),
                Err(err) => (err_resp(err), false),
            }
        }
        Request::Shutdown => (Response::Pong, true),
    }
}

fn run_probe(backend: &mut dyn MonitorBackend) -> io::Result<()> {
    let monitors = backend.enumerate(true);
    let json = serde_json::to_string_pretty(&monitors)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{json}")?;
    writeln!(stdout, "--- Summary ({} monitor(s)) ---", monitors.len())?;
    for (idx, m) in monitors.iter().enumerate() {
        let inputs_str = if m.inputs.is_empty() {
            "none".to_string()
        } else {
            m.inputs
                .iter()
                .map(|inp| format!("{}(0x{:02X})", inp.label, inp.code))
                .collect::<Vec<_>>()
                .join(", ")
        };
        writeln!(
            stdout,
            "[{}] {} [{}] | type={:?} | bright={}% ({}/{}..={}) | contrast={}({}) | vol={}({}) mute={}({}) | hdr={} | inputs=[{}] | power={}({})",
            idx + 1,
            m.name,
            m.connector,
            m.monitor_type,
            m.brightness,
            m.brightness_raw,
            m.brightness_min,
            m.brightness_max,
            m.contrast,
            if m.supports_contrast { "yes" } else { "no" },
            m.volume,
            if m.supports_volume { "yes" } else { "no" },
            m.muted,
            if m.supports_mute { "yes" } else { "no" },
            m.is_hdr,
            inputs_str,
            m.power_on,
            if m.supports_power { "yes" } else { "no" },
        )?;
    }
    stdout.flush()
}

fn run_worker(backend: &mut dyn MonitorBackend) -> io::Result<()> {
    let stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();

    write_response(&mut stdout, &Response::Ready)?;

    for line_res in stdin.lines() {
        let line = match line_res {
            Ok(l) => l,
            Err(_) => break,
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (resp, should_exit) = match decode_json_line::<Request>(trimmed) {
            Ok(req) => handle_request(backend, req),
            Err(err) => (
                Response::Error {
                    code: "bad_request".to_string(),
                    message: err.to_string(),
                },
                false,
            ),
        };
        write_response(&mut stdout, &resp)?;
        if should_exit {
            break;
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let opts = parse_args();
    let mut backend = build_backend(opts.mock);
    match opts.mode {
        CliMode::Probe => run_probe(backend.as_mut()),
        CliMode::Worker => run_worker(backend.as_mut()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use backend::{input_code_label, parse_device_path, parse_input_sources_from_capabilities};

    #[test]
    fn mock_worker_roundtrip_all_vcp_and_power_commands() {
        let mut backend = MockBackend::new();

        let (resp, exit) = handle_request(&mut backend, Request::Ping);
        assert!(!exit);
        assert_eq!(resp, Response::Pong);

        let (resp, _) = handle_request(
            &mut backend,
            Request::Enumerate {
                include_capabilities: true,
            },
        );
        let monitors = match resp {
            Response::Monitors(m) => m,
            other => panic!("expected Monitors, got {other:?}"),
        };
        assert_eq!(monitors.len(), 2);
        let first_id = monitors[0].id.clone();

        let (resp, _) = handle_request(
            &mut backend,
            Request::SetBrightness {
                id: first_id.clone(),
                value: 150,
            },
        );
        assert_eq!(
            resp,
            Response::BrightnessUpdated {
                id: first_id.clone(),
                value: 100,
                raw: 100,
            }
        );

        let (resp, _) = handle_request(
            &mut backend,
            Request::SetContrast {
                id: first_id.clone(),
                value: 42,
            },
        );
        assert_eq!(
            resp,
            Response::FeatureUpdated {
                id: first_id.clone(),
                code: 0x12,
                value: 42,
                max: 100,
            }
        );

        let (resp, _) = handle_request(
            &mut backend,
            Request::SetVolume {
                id: first_id.clone(),
                value: 65,
            },
        );
        assert!(matches!(
            resp,
            Response::FeatureUpdated {
                code: 0x62,
                value: 65,
                ..
            }
        ));

        let (resp, _) = handle_request(
            &mut backend,
            Request::SetMute {
                id: first_id.clone(),
                muted: true,
            },
        );
        assert!(matches!(
            resp,
            Response::FeatureUpdated {
                code: 0x8D,
                value: 1,
                ..
            }
        ));

        let (resp, _) = handle_request(
            &mut backend,
            Request::SetInput {
                id: first_id.clone(),
                code: 0x11,
            },
        );
        assert!(matches!(
            resp,
            Response::FeatureUpdated {
                code: 0x60,
                value: 0x11,
                ..
            }
        ));

        let (resp, _) = handle_request(
            &mut backend,
            Request::SetPower {
                id: first_id.clone(),
                on: false,
            },
        );
        assert!(matches!(
            resp,
            Response::FeatureUpdated {
                code: 0xD6,
                value: 5,
                ..
            }
        ));

        let (resp, _) = handle_request(
            &mut backend,
            Request::SetSdrWhiteLevel {
                id: first_id.clone(),
                percent: 50,
            },
        );
        assert!(matches!(
            resp,
            Response::BrightnessUpdated {
                value: 50,
                raw: 280,
                ..
            }
        ));

        let (resp, _) = handle_request(
            &mut backend,
            Request::SetGammaBrightness {
                id: first_id.clone(),
                percent: 5,
            },
        );
        assert!(matches!(
            resp,
            Response::BrightnessUpdated {
                value: 20,
                raw: 20,
                ..
            }
        ));

        let (resp, _) = handle_request(
            &mut backend,
            Request::GetVcpFeature {
                id: first_id.clone(),
                code: 0x12,
            },
        );
        assert!(matches!(
            resp,
            Response::FeatureUpdated {
                code: 0x12,
                value: 42,
                ..
            }
        ));

        let (resp, _) = handle_request(
            &mut backend,
            Request::SetVcpFeature {
                id: first_id,
                code: 0x12,
                value: 77,
            },
        );
        assert!(matches!(
            resp,
            Response::FeatureUpdated {
                code: 0x12,
                value: 77,
                ..
            }
        ));

        let (resp, exit) = handle_request(&mut backend, Request::Shutdown);
        assert!(exit);
        assert_eq!(resp, Response::Pong);
    }

    #[test]
    fn capabilities_parser_extracts_unique_input_sources_and_labels() {
        let caps =
            "(prot(monitor)type(lcd)vcp(02 04 10 12 60(0F 11 11 12 1B ZZ) 62 8D D6(01 04 05)))";
        let inputs = parse_input_sources_from_capabilities(caps);
        let codes: Vec<u16> = inputs.iter().map(|i| i.code).collect();
        assert_eq!(codes, vec![0x0F, 0x11, 0x12, 0x1B]);
        assert_eq!(inputs[0].label, "DisplayPort-1");
        assert_eq!(inputs[1].label, "HDMI-1");
        assert_eq!(inputs[2].label, "HDMI-2");
        assert_eq!(inputs[3].label, "0x1B");
        assert_eq!(input_code_label(0x01), "VGA-1");
        assert_eq!(input_code_label(0x03), "DVI-1");
        assert_eq!(input_code_label(0x10), "DisplayPort-2");
    }

    #[test]
    fn mock_unsupported_contrast_and_missing_monitor_errors() {
        let mut backend = MockBackend::new();
        let monitors = backend.enumerate(true);
        let internal_id = monitors[1].id.clone();

        let (resp, exit) = handle_request(
            &mut backend,
            Request::SetContrast {
                id: internal_id,
                value: 50,
            },
        );
        assert!(!exit);
        assert!(matches!(resp, Response::Error { code, .. } if code == "unsupported"));

        let (resp, exit) = handle_request(
            &mut backend,
            Request::SetBrightness {
                id: "NO_SUCH_MONITOR".to_string(),
                value: 50,
            },
        );
        assert!(!exit);
        assert!(matches!(resp, Response::Error { code, .. } if code == "not_found"));
    }

    #[test]
    fn parse_windows_device_path_extracts_hwid() {
        let path =
            r"\\?\DISPLAY#DELA1C2#4&1a2b3c4d&0&UID12345#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";
        let (id, key, hwid) = parse_device_path(path, 0);
        assert_eq!(id, r"DISPLAY\DELA1C2\4&1a2b3c4d&0&UID12345");
        assert_eq!(key, "DELA1C2_4&1a2b3c4d&0&UID12345");
        assert_eq!(hwid, vec!["DISPLAY", "DELA1C2", "4&1a2b3c4d&0&UID12345"]);
    }

    #[test]
    fn identical_model_monitors_have_distinct_ids_and_keys() {
        let p1 = r"\\?\DISPLAY#DMS2380#4&141c4825&e&UID8517#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";
        let p2 = r"\\?\DISPLAY#DMS2380#4&141c4825&e&UID4165#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";
        let (id1, key1, _) = parse_device_path(p1, 0);
        let (id2, key2, _) = parse_device_path(p2, 1);
        assert_ne!(id1, id2);
        assert_ne!(key1, key2);
    }

    #[cfg(windows)]
    #[test]
    fn gamma_ramp_identity_and_floor_clamp() {
        let identity = win_display::build_gamma_ramp(100);
        for channel in &identity {
            for (i, &val) in channel.iter().enumerate() {
                assert_eq!(val, (i as u16) * 257);
            }
        }
        let floored = win_display::build_gamma_ramp(0);
        let min20 = win_display::build_gamma_ramp(20);
        assert_eq!(floored, min20);
        assert_eq!(min20[0][255], (255.0f32 * 257.0 * 0.2).round() as u16);
    }
}
