mod backend;
#[cfg(windows)]
mod win_display;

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
    let line = encode_json_line(resp)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    out.write_all(line.as_bytes())?;
    out.flush()
}

fn handle_request(backend: &mut dyn MonitorBackend, req: Request) -> (Response, bool) {
    match req {
        Request::Ping => (Response::Pong, false),
        Request::Enumerate {
            include_capabilities,
        } => (Response::Monitors(backend.enumerate(include_capabilities)), false),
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
            Err(err) => (
                Response::Error {
                    code: err.code.to_string(),
                    message: err.message,
                },
                false,
            ),
        },
        Request::SetContrast { id, value } => match backend.set_contrast(&id, value) {
            Ok((val, raw)) => (
                Response::BrightnessUpdated {
                    id,
                    value: val,
                    raw,
                },
                false,
            ),
            Err(err) => (
                Response::Error {
                    code: err.code.to_string(),
                    message: err.message,
                },
                false,
            ),
        },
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
        writeln!(
            stdout,
            "[{}] {} | type={:?} | brightness={}% (raw {}/{}..={}) | contrast={}({}) | hdr={} | internal={} | disabled={}",
            idx + 1,
            m.name,
            m.monitor_type,
            m.brightness,
            m.brightness_raw,
            m.brightness_min,
            m.brightness_max,
            m.contrast,
            if m.supports_contrast { "yes" } else { "no" },
            m.is_hdr,
            m.is_internal,
            m.disabled
        )?;
    }
    stdout.flush()
}

fn run_worker(backend: &mut dyn MonitorBackend) -> io::Result<()> {
    let stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();

    // Signal readiness to parent process immediately.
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
    use backend::parse_device_path;

    #[test]
    fn mock_worker_roundtrip_ping_enumerate_set_shutdown() {
        let mut backend = MockBackend::new();

        let (resp, exit) = handle_request(&mut backend, Request::Ping);
        assert!(!exit);
        assert_eq!(resp, Response::Pong);

        let (resp, exit) = handle_request(
            &mut backend,
            Request::Enumerate {
                include_capabilities: true,
            },
        );
        assert!(!exit);
        let monitors = match resp {
            Response::Monitors(m) => m,
            other => panic!("expected Monitors, got {other:?}"),
        };
        assert_eq!(monitors.len(), 2);
        let first_id = monitors[0].id.clone();

        let (resp, exit) = handle_request(
            &mut backend,
            Request::SetBrightness {
                id: first_id.clone(),
                value: 150,
            },
        );
        assert!(!exit);
        assert_eq!(
            resp,
            Response::BrightnessUpdated {
                id: first_id.clone(),
                value: 100,
                raw: 100,
            }
        );

        let (resp, exit) = handle_request(
            &mut backend,
            Request::SetContrast {
                id: first_id.clone(),
                value: 42,
            },
        );
        assert!(!exit);
        assert_eq!(
            resp,
            Response::BrightnessUpdated {
                id: first_id,
                value: 42,
                raw: 42,
            }
        );

        let (resp, exit) = handle_request(&mut backend, Request::Shutdown);
        assert!(exit);
        assert_eq!(resp, Response::Pong);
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
        let path = r"\\?\DISPLAY#DELA1C2#4&1a2b3c4d&0&UID12345#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";
        let (id, key, hwid) = parse_device_path(path, 0);
        assert_eq!(id, r"DISPLAY\DELA1C2\4&1a2b3c4d&0&UID12345");
        assert_eq!(key, "DELA1C2_4&1a2b3c4d&0&UID12345");
        assert_eq!(hwid, vec!["DISPLAY", "DELA1C2", "4&1a2b3c4d&0&UID12345"]);
    }
}
