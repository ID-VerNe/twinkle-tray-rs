mod backend;
#[cfg(windows)]
mod win_display;
mod wmi;

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::io::{self, BufRead, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use backend::{MockBackend, MonitorBackend};
use tt_core::{
    decode_json_line, default_logger, encode_json_line, BrightnessChannel, DdcQuarantine,
    DdcSentinel, Event, Request, Response,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CliMode {
    Worker,
    Probe,
}

#[derive(Debug, Clone, Copy)]
struct CliOptions {
    mode: CliMode,
    mock: bool,
    json_only: bool,
}

fn parse_args() -> CliOptions {
    let mut mode = CliMode::Worker;
    let mut mock = false;
    let mut json_only = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--probe" => mode = CliMode::Probe,
            "--worker" => mode = CliMode::Worker,
            "--mock" => mock = true,
            "--json" => json_only = true,
            _ => {}
        }
    }
    CliOptions {
        mode,
        mock,
        json_only,
    }
}

/// Inspects `sentinel` on startup; if a previous run crashed during DDC/CI I/O:
/// - When 1 unique monitor was active, quarantines that `monitor_id`, clears the sentinel,
///   logs the event, and returns `Some(Event::WorkerWarning)`.
/// - When 2+ distinct monitors were active concurrently, avoids quarantining an innocent
///   display and records those candidate IDs on `backend` so the startup enumeration pass
///   probes them sequentially to isolate any repeat crash.
#[cfg_attr(not(windows), allow(dead_code))]
fn process_startup_sentinel(
    sentinel: &DdcSentinel,
    quarantine: &DdcQuarantine,
    backend: &dyn MonitorBackend,
) -> Option<Event> {
    let active_states = sentinel.active_previous_run_states();
    if active_states.is_empty() {
        return None;
    }

    let mut by_monitor: BTreeMap<String, tt_core::SentinelState> = BTreeMap::new();
    for state in active_states {
        let replace = by_monitor
            .get(&state.monitor_id)
            .is_none_or(|prev| state.timestamp_epoch_ms >= prev.timestamp_epoch_ms);
        if replace {
            by_monitor.insert(state.monitor_id.clone(), state);
        }
    }

    if by_monitor.len() == 1 {
        let prev = by_monitor.into_values().next()?;
        let _ = quarantine.add(&prev.monitor_id, &prev.operation);
        backend.quarantine_monitor(&prev.monitor_id);
        let _ = sentinel.clear();
        let msg = format!(
            "Display '{}' was quarantined after an unexpected DDC/CI exit during '{}'. You can re-enable DDC/CI from the tray panel.",
            prev.monitor_id, prev.operation
        );
        default_logger().warn("tt-monitor", &msg);
        eprintln!("tt-monitor: {msg}");
        Some(Event::WorkerWarning { message: msg })
    } else {
        let candidates: BTreeSet<String> = by_monitor.keys().cloned().collect();
        let candidate_summary = candidates.iter().cloned().collect::<Vec<_>>().join(", ");
        backend.set_sequential_probe_candidates(candidates);
        let _ = sentinel.clear();
        let msg = format!(
            "Multiple displays ({candidate_summary}) were active concurrently during a previous unexpected DDC/CI exit; skipping quarantine and probing them sequentially on startup to isolate any failing display."
        );
        default_logger().warn("tt-monitor", &msg);
        eprintln!("tt-monitor: {msg}");
        None
    }
}

fn build_backend(mock: bool) -> (Arc<dyn MonitorBackend>, Vec<Event>) {
    if mock {
        return (Arc::new(MockBackend::new()), Vec::new());
    }
    #[cfg(windows)]
    {
        let wb = win_display::WindowsBackend::new();
        let mut events = Vec::new();
        if let Some(ev) = process_startup_sentinel(wb.sentinel(), wb.quarantine(), &wb) {
            events.push(ev);
        }
        (Arc::new(wb), events)
    }
    #[cfg(not(windows))]
    {
        (Arc::new(MockBackend::new()), Vec::new())
    }
}

fn write_response_locked<W: Write>(out: &Mutex<W>, resp: &Response) -> io::Result<()> {
    let line = encode_json_line(resp).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut guard = out.lock().unwrap_or_else(|p| p.into_inner());
    guard.write_all(line.as_bytes())?;
    guard.flush()
}

fn write_event_locked<W: Write>(out: &Mutex<W>, event: &Event) -> io::Result<()> {
    let line =
        encode_json_line(event).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut guard = out.lock().unwrap_or_else(|p| p.into_inner());
    guard.write_all(line.as_bytes())?;
    guard.flush()
}

fn err_resp(err: backend::BackendError, monitor_id: Option<String>) -> Response {
    Response::Error {
        code: err.code.to_string(),
        message: err.message,
        monitor_id,
    }
}

fn handle_request(backend: &dyn MonitorBackend, req: Request) -> (Response, bool) {
    match req {
        Request::Ping => (Response::Pong, false),
        Request::ApplyWorkerConfig(config) => {
            backend.apply_config(config);
            (Response::Pong, false)
        }
        Request::ClearQuarantine { monitor_id } => {
            backend.clear_quarantine(&monitor_id);
            (Response::Monitors(backend.refresh_all()), false)
        }
        Request::Enumerate {
            include_capabilities,
        } => (
            Response::Monitors(backend.enumerate(include_capabilities)),
            false,
        ),
        Request::RefreshAll => (Response::Monitors(backend.refresh_all()), false),
        Request::SetBrightness { id, value } => match backend.set_brightness(&id, value) {
            Ok((val, raw)) => (
                Response::BrightnessUpdated {
                    id,
                    value: val,
                    raw,
                    channel: BrightnessChannel::Hardware,
                },
                false,
            ),
            Err(err) => (err_resp(err, Some(id)), false),
        },
        Request::SetContrast { id, value } => match backend.set_contrast(&id, value) {
            Ok((_, raw, max)) => (
                Response::FeatureUpdated {
                    id,
                    code: 0x12,
                    value: raw,
                    max,
                },
                false,
            ),
            Err(err) => (err_resp(err, Some(id)), false),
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
            Err(err) => (err_resp(err, Some(id)), false),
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
            Err(err) => (err_resp(err, Some(id)), false),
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
            Err(err) => (err_resp(err, Some(id)), false),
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
            Err(err) => (err_resp(err, Some(id)), false),
        },
        Request::SetSdrWhiteLevel { id, percent } => {
            match backend.set_sdr_white_level(&id, percent) {
                Ok((val, nits)) => (
                    Response::BrightnessUpdated {
                        id,
                        value: val,
                        raw: nits,
                        channel: BrightnessChannel::Sdr,
                    },
                    false,
                ),
                Err(err) => (err_resp(err, Some(id)), false),
            }
        }
        Request::SetGammaBrightness { id, percent } => {
            match backend.set_gamma_brightness(&id, percent) {
                Ok((val, raw)) => (
                    Response::BrightnessUpdated {
                        id,
                        value: val,
                        raw,
                        channel: BrightnessChannel::Gamma,
                    },
                    false,
                ),
                Err(err) => (err_resp(err, Some(id)), false),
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
            Err(err) => (err_resp(err, Some(id)), false),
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
                Err(err) => (err_resp(err, Some(id)), false),
            }
        }
        Request::Shutdown => (Response::Pong, true),
    }
}

fn run_probe(backend: &dyn MonitorBackend, json_only: bool) -> io::Result<()> {
    let monitors = backend.enumerate(true);
    let json = serde_json::to_string_pretty(&monitors)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{json}")?;
    if json_only {
        return stdout.flush();
    }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ContinuousKind {
    Brightness,
    Contrast,
    Volume,
    SdrWhiteLevel,
    GammaBrightness,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShutdownMode {
    Drain,
    Immediate,
}

trait CoalescingMailbox: Default + Send + 'static {
    type Item: Send + 'static;

    fn push(&mut self, item: Self::Item);
    fn pop(&mut self) -> Option<Self::Item>;
}

#[derive(Default)]
struct MailboxState<M> {
    queue: M,
    shutdown: Option<ShutdownMode>,
}

struct MailboxWorker<M: CoalescingMailbox> {
    mailbox: Arc<(Mutex<MailboxState<M>>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl<M: CoalescingMailbox> MailboxWorker<M> {
    fn spawn<F>(thread_name: String, panic_msg: &'static str, mut handler: F) -> Self
    where
        F: FnMut(M::Item) -> bool + Send + 'static,
    {
        let mailbox = Arc::new((Mutex::new(MailboxState::<M>::default()), Condvar::new()));
        let mailbox_thread = mailbox.clone();
        let handle = thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                let (lock, cv) = &*mailbox_thread;
                loop {
                    let item = {
                        let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
                        loop {
                            if guard.shutdown == Some(ShutdownMode::Immediate) {
                                return;
                            }
                            if let Some(item) = guard.queue.pop() {
                                break item;
                            }
                            if guard.shutdown == Some(ShutdownMode::Drain) {
                                return;
                            }
                            guard = cv.wait(guard).unwrap_or_else(|p| p.into_inner());
                        }
                    };
                    if !handler(item) {
                        return;
                    }
                }
            })
            .expect(panic_msg);

        Self {
            mailbox,
            handle: Some(handle),
        }
    }

    fn push(&self, item: M::Item) {
        let (lock, cv) = &*self.mailbox;
        let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        guard.queue.push(item);
        cv.notify_one();
    }

    fn signal_stop(&self, mode: ShutdownMode) {
        let (lock, cv) = &*self.mailbox;
        let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        guard.shutdown = Some(mode);
        cv.notify_all();
    }

    fn join(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Default)]
struct MonitorMailbox {
    discrete: VecDeque<Request>,
    latest_continuous: BTreeMap<ContinuousKind, Request>,
    continuous_order: VecDeque<ContinuousKind>,
}

impl CoalescingMailbox for MonitorMailbox {
    type Item = Request;

    fn push(&mut self, req: Request) {
        let kind = match &req {
            Request::SetBrightness { .. } => Some(ContinuousKind::Brightness),
            Request::SetContrast { .. } => Some(ContinuousKind::Contrast),
            Request::SetVolume { .. } => Some(ContinuousKind::Volume),
            Request::SetSdrWhiteLevel { .. } => Some(ContinuousKind::SdrWhiteLevel),
            Request::SetGammaBrightness { .. } => Some(ContinuousKind::GammaBrightness),
            _ => None,
        };
        if let Some(k) = kind {
            if !self.latest_continuous.contains_key(&k) {
                self.continuous_order.push_back(k);
            }
            self.latest_continuous.insert(k, req);
        } else {
            self.discrete.push_back(req);
        }
    }

    fn pop(&mut self) -> Option<Request> {
        if let Some(req) = self.discrete.pop_front() {
            return Some(req);
        }
        while let Some(kind) = self.continuous_order.pop_front() {
            if let Some(req) = self.latest_continuous.remove(&kind) {
                return Some(req);
            }
        }
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnumJob {
    Enumerate { include_capabilities: bool },
    RefreshAll,
}

impl EnumJob {
    fn strength(self) -> u8 {
        match self {
            EnumJob::Enumerate {
                include_capabilities: false,
            } => 1,
            EnumJob::Enumerate {
                include_capabilities: true,
            } => 2,
            EnumJob::RefreshAll => 3,
        }
    }

    fn merge(existing: Option<Self>, incoming: Self) -> Self {
        match existing {
            Some(prev) if prev.strength() >= incoming.strength() => prev,
            _ => incoming,
        }
    }
}

#[derive(Default)]
struct EnumMailbox {
    pending: Option<EnumJob>,
}

impl CoalescingMailbox for EnumMailbox {
    type Item = EnumJob;

    fn push(&mut self, job: EnumJob) {
        self.pending = Some(EnumJob::merge(self.pending, job));
    }

    fn pop(&mut self) -> Option<EnumJob> {
        self.pending.take()
    }
}

fn request_monitor_id(req: &Request) -> Option<&str> {
    match req {
        Request::SetBrightness { id, .. }
        | Request::SetContrast { id, .. }
        | Request::SetVolume { id, .. }
        | Request::SetMute { id, .. }
        | Request::SetInput { id, .. }
        | Request::SetPower { id, .. }
        | Request::SetSdrWhiteLevel { id, .. }
        | Request::SetGammaBrightness { id, .. }
        | Request::SetVcpFeature { id, .. }
        | Request::GetVcpFeature { id, .. } => Some(id.as_str()),
        Request::Ping
        | Request::ApplyWorkerConfig(_)
        | Request::ClearQuarantine { .. }
        | Request::Enumerate { .. }
        | Request::RefreshAll
        | Request::Shutdown => None,
    }
}

#[cfg(test)]
fn run_worker_with_io<R: BufRead, W: Write + Send + 'static>(
    backend: Arc<dyn MonitorBackend>,
    reader: R,
    writer: W,
) -> io::Result<()> {
    run_worker_with_io_and_events(backend, reader, writer, Vec::new())
}

fn run_worker_with_io_and_events<R: BufRead, W: Write + Send + 'static>(
    backend: Arc<dyn MonitorBackend>,
    reader: R,
    writer: W,
    startup_events: Vec<Event>,
) -> io::Result<()> {
    let out = Arc::new(Mutex::new(writer));
    write_response_locked(&out, &Response::Ready)?;
    for ev in &startup_events {
        write_event_locked(&out, ev)?;
    }

    let enum_backend = backend.clone();
    let enum_out = out.clone();
    let mut enum_worker: MailboxWorker<EnumMailbox> = MailboxWorker::spawn(
        "tt-enum-worker".into(),
        "failed to spawn enumeration worker thread",
        move |job| {
            let monitors = match job {
                EnumJob::Enumerate {
                    include_capabilities,
                } => enum_backend.enumerate(include_capabilities),
                EnumJob::RefreshAll => enum_backend.refresh_all(),
            };
            write_response_locked(&enum_out, &Response::Monitors(monitors)).is_ok()
        },
    );

    let mut monitor_workers: HashMap<String, MailboxWorker<MonitorMailbox>> = HashMap::new();
    let mut shutdown_requested = false;

    for line_res in reader.lines() {
        let line = match line_res {
            Ok(l) => l,
            Err(_) => break,
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req = match decode_json_line::<Request>(trimmed) {
            Ok(req) => req,
            Err(err) => {
                write_response_locked(
                    &out,
                    &Response::Error {
                        code: "bad_request".to_string(),
                        message: err.to_string(),
                        monitor_id: None,
                    },
                )?;
                continue;
            }
        };

        match req {
            Request::Ping => {
                write_response_locked(&out, &Response::Pong)?;
            }
            Request::ApplyWorkerConfig(config) => {
                backend.apply_config(config);
                write_response_locked(&out, &Response::Pong)?;
            }
            Request::ClearQuarantine { monitor_id } => {
                backend.clear_quarantine(&monitor_id);
                enum_worker.push(EnumJob::RefreshAll);
            }
            Request::Enumerate {
                include_capabilities,
            } => {
                enum_worker.push(EnumJob::Enumerate {
                    include_capabilities,
                });
            }
            Request::RefreshAll => {
                enum_worker.push(EnumJob::RefreshAll);
            }
            Request::Shutdown => {
                shutdown_requested = true;
                break;
            }
            other => {
                if let Some(mon_id) = request_monitor_id(&other).map(ToOwned::to_owned) {
                    let worker = monitor_workers.entry(mon_id.clone()).or_insert_with(|| {
                        let thread_name =
                            format!("tt-mon-{}", mon_id.chars().take(24).collect::<String>());
                        let mon_backend = backend.clone();
                        let mon_out = out.clone();
                        MailboxWorker::spawn(
                            thread_name,
                            "failed to spawn per-monitor worker thread",
                            move |req| {
                                let (resp, _) = handle_request(mon_backend.as_ref(), req);
                                write_response_locked(&mon_out, &resp).is_ok()
                            },
                        )
                    });
                    worker.push(other);
                }
            }
        }
    }

    let stop_mode = if shutdown_requested {
        ShutdownMode::Immediate
    } else {
        ShutdownMode::Drain
    };
    enum_worker.signal_stop(stop_mode);
    for worker in monitor_workers.values() {
        worker.signal_stop(stop_mode);
    }
    for worker in monitor_workers.values_mut() {
        worker.join();
    }
    enum_worker.join();

    if shutdown_requested {
        write_response_locked(&out, &Response::Pong)?;
    }
    Ok(())
}

fn run_worker(backend: Arc<dyn MonitorBackend>, startup_events: Vec<Event>) -> io::Result<()> {
    let stdin = io::stdin().lock();
    run_worker_with_io_and_events(backend, stdin, io::stdout(), startup_events)
}

fn main() -> io::Result<()> {
    let opts = parse_args();
    let (backend, startup_events) = build_backend(opts.mock);
    match opts.mode {
        CliMode::Probe => run_probe(backend.as_ref(), opts.json_only),
        CliMode::Worker => run_worker(backend, startup_events),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use backend::{
        fallback_input_sources, input_code_label, parse_capabilities, parse_device_path,
        BackendError, HandleCache, LiveControlState, MonitorStateCache, StaticCapabilities,
    };
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    use tt_core::{percent_to_raw, InputSource, MonitorInfo};

    #[test]
    fn mock_worker_roundtrip_all_vcp_and_power_commands() {
        let backend = MockBackend::new();

        let (resp, exit) = handle_request(&backend, Request::Ping);
        assert!(!exit);
        assert_eq!(resp, Response::Pong);

        let (resp, _) = handle_request(
            &backend,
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
            &backend,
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
                channel: BrightnessChannel::Hardware,
            }
        );

        let (resp, _) = handle_request(
            &backend,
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
            &backend,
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
            &backend,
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
            &backend,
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
            &backend,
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
            &backend,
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
                channel: BrightnessChannel::Sdr,
                ..
            }
        ));

        let (resp, _) = handle_request(
            &backend,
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
                channel: BrightnessChannel::Gamma,
                ..
            }
        ));

        let (resp, _) = handle_request(
            &backend,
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
            &backend,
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

        let (resp, exit) = handle_request(&backend, Request::Shutdown);
        assert!(exit);
        assert_eq!(resp, Response::Pong);
    }

    #[test]
    fn capabilities_parser_extracts_unique_input_sources_and_labels() {
        let caps =
            "(prot(monitor)type(lcd)vcp(02 04 10 12 60(0F 11 11 12 1B ZZ) 62 8D D6(01 04 05)))";
        let inputs = parse_capabilities(caps).input_sources;
        let codes: Vec<u16> = inputs.iter().map(|i| i.code).collect();
        assert_eq!(codes, vec![0x0F, 0x11, 0x12, 0x1B]);
        assert_eq!(inputs[0].label, "DisplayPort-1");
        assert_eq!(inputs[1].label, "HDMI-1");
        assert_eq!(inputs[2].label, "HDMI-2");
        assert_eq!(inputs[3].label, "USB-C");
        assert_eq!(input_code_label(0x01), "VGA-1");
        assert_eq!(input_code_label(0x03), "DVI-1");
        assert_eq!(input_code_label(0x10), "DisplayPort-2");
        assert_eq!(input_code_label(0x1B), "USB-C");
        assert_eq!(input_code_label(0x99), "Input 0x99");
    }

    #[test]
    fn capabilities_parser_gates_advertised_vcp_codes_and_falls_back_when_missing() {
        let caps = "(prot(monitor)type(lcd)vcp(10 12 60(0F 11)))";
        let parsed = parse_capabilities(caps);
        assert!(parsed.should_gate());
        assert!(parsed.supports(0x10));
        assert!(parsed.supports(0x12));
        assert!(parsed.supports(0x60));
        // Unadvertised features must be gated out (zero VCP reads).
        assert!(!parsed.supports(0x62));
        assert!(!parsed.supports(0x8D));
        assert!(!parsed.supports(0xD6));
        assert_eq!(parsed.input_sources.len(), 2);

        // Missing vcp(...) block triggers fallback.
        let missing = parse_capabilities("(prot(monitor)type(lcd))");
        assert!(!missing.has_vcp_block);
        assert!(!missing.should_gate());

        // Empty vcp() block triggers fallback.
        let empty = parse_capabilities("(prot(monitor)vcp())");
        assert!(empty.has_vcp_block);
        assert!(!empty.should_gate());
    }

    #[test]
    fn mock_unsupported_contrast_and_missing_monitor_errors() {
        let backend = MockBackend::new();
        let monitors = backend.enumerate(true);
        let internal_id = monitors[1].id.clone();

        let (resp, exit) = handle_request(
            &backend,
            Request::SetContrast {
                id: internal_id.clone(),
                value: 50,
            },
        );
        assert!(!exit);
        assert!(matches!(
            resp,
            Response::Error {
                code,
                monitor_id: Some(mid),
                ..
            } if code == "unsupported" && mid == internal_id
        ));

        let (resp, exit) = handle_request(
            &backend,
            Request::SetBrightness {
                id: "NO_SUCH_MONITOR".to_string(),
                value: 50,
            },
        );
        assert!(!exit);
        assert!(matches!(
            resp,
            Response::Error {
                code,
                monitor_id: Some(mid),
                ..
            } if code == "not_found" && mid == "NO_SUCH_MONITOR"
        ));
    }

    #[test]
    fn contrast_scaling_uses_non_100_hardware_bounds() {
        let mut monitors = MonitorInfo::mock_monitors();
        monitors[0].supports_contrast = true;
        monitors[0].features.insert(0x12, (128, 255));
        let id = monitors[0].id.clone();
        let backend = MockBackend::with_monitors(monitors);

        let (resp, _) = handle_request(
            &backend,
            Request::SetContrast {
                id: id.clone(),
                value: 50,
            },
        );
        assert_eq!(
            resp,
            Response::FeatureUpdated {
                id,
                code: 0x12,
                value: percent_to_raw(50, 0, 255),
                max: 255,
            }
        );
    }

    #[test]
    fn handle_cache_reuses_handles_retries_once_on_io_error_and_evicts_on_clear() {
        let cache: HandleCache<usize> = HandleCache::new();
        let opens = AtomicUsize::new(0);
        let ops = AtomicUsize::new(0);

        // First call opens handle 1; subsequent calls reuse it without reopening.
        for _ in 0..5 {
            let val = cache
                .with_handle(
                    "mon1",
                    || Ok(opens.fetch_add(1, Ordering::SeqCst) + 1),
                    |h| {
                        ops.fetch_add(1, Ordering::SeqCst);
                        Ok(*h)
                    },
                )
                .unwrap();
            assert_eq!(val, 1);
        }
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        assert_eq!(ops.load(Ordering::SeqCst), 5);

        // Simulated stale handle I/O error triggers single eviction + reopen + retry.
        let mut failed_once = false;
        let recovered = cache
            .with_handle(
                "mon1",
                || Ok(opens.fetch_add(1, Ordering::SeqCst) + 1),
                |h| {
                    if !failed_once {
                        failed_once = true;
                        Err(BackendError::io("stale handle"))
                    } else {
                        Ok(*h)
                    }
                },
            )
            .unwrap();
        assert_eq!(recovered, 2);
        assert_eq!(opens.load(Ordering::SeqCst), 2);

        // Consecutive I/O errors propagate and leave no stale handle in cache.
        let err = cache
            .with_handle(
                "mon1",
                || Ok(opens.fetch_add(1, Ordering::SeqCst) + 1),
                |_| Err::<usize, BackendError>(BackendError::io("persistent failure")),
            )
            .unwrap_err();
        assert_eq!(err.code, "io_error");
        assert_eq!(opens.load(Ordering::SeqCst), 3);

        // Next call after eviction opens a fresh handle.
        let fresh = cache
            .with_handle(
                "mon1",
                || Ok(opens.fetch_add(1, Ordering::SeqCst) + 1),
                |h| Ok(*h),
            )
            .unwrap();
        assert_eq!(fresh, 4);

        // Clear (as in enumerate) evicts all cached handles.
        cache.clear();
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn monitor_state_cache_separates_static_caps_from_live_state_and_prunes() {
        let cache = MonitorStateCache::new();
        let caps = StaticCapabilities {
            supports_contrast: true,
            contrast_min: 10,
            contrast_max: 210,
            supports_volume: true,
            volume_max: 64,
            supports_mute: true,
            supports_power: true,
            supports_input: true,
            inputs: vec![InputSource::new(0x0F, "DisplayPort-1")],
            discovery_complete: true,
        };
        let live = LiveControlState {
            contrast: 50,
            volume: 30,
            muted: false,
            power_on: true,
            current_input: Some(0x0F),
            features: BTreeMap::new(),
        };
        cache.upsert("mon1".into(), caps.clone(), live);
        cache.upsert(
            "mon2".into(),
            StaticCapabilities::default(),
            LiveControlState::default(),
        );

        assert_eq!(cache.contrast_bounds("mon1"), (10, 210));
        assert_eq!(cache.contrast_bounds("missing"), (0, 100));

        // User modifies live controls; static capabilities remain intact.
        cache.update_live("mon1", |l| {
            l.contrast = 80;
            l.volume = 75;
            l.muted = true;
            l.current_input = Some(0x11);
        });
        let (snap_caps, snap_live) = cache.snapshot("mon1");
        assert_eq!(snap_caps.unwrap(), caps);
        let snap_live = snap_live.unwrap();
        assert_eq!(snap_live.contrast, 80);
        assert_eq!(snap_live.volume, 75);
        assert!(snap_live.muted);
        assert_eq!(snap_live.current_input, Some(0x11));

        // Pruning inactive monitors removes mon2 while retaining mon1.
        let mut active = BTreeSet::new();
        active.insert("mon1".to_string());
        cache.prune_inactive(&active);
        assert!(cache.snapshot("mon1").0.is_some());
        assert!(cache.snapshot("mon2").0.is_none());
        assert!(cache.snapshot("mon2").1.is_none());
    }

    struct DelayedMockBackend {
        inner: MockBackend,
        slow_monitor_id: String,
        delay: Duration,
    }

    impl MonitorBackend for DelayedMockBackend {
        fn enumerate(&self, include_capabilities: bool) -> Vec<MonitorInfo> {
            self.inner.enumerate(include_capabilities)
        }

        fn set_brightness(&self, id: &str, value: u8) -> Result<(u8, u32), BackendError> {
            if id == self.slow_monitor_id {
                thread::sleep(self.delay);
            }
            self.inner.set_brightness(id, value)
        }

        fn set_contrast(&self, id: &str, value: u8) -> Result<(u8, u32, u32), BackendError> {
            self.inner.set_contrast(id, value)
        }

        fn set_volume(&self, id: &str, value: u8) -> Result<(u8, u32, u32), BackendError> {
            self.inner.set_volume(id, value)
        }

        fn set_mute(&self, id: &str, muted: bool) -> Result<u32, BackendError> {
            self.inner.set_mute(id, muted)
        }

        fn set_input(&self, id: &str, code: u16) -> Result<u32, BackendError> {
            self.inner.set_input(id, code)
        }

        fn set_power(&self, id: &str, on: bool) -> Result<u32, BackendError> {
            self.inner.set_power(id, on)
        }

        fn set_sdr_white_level(&self, id: &str, percent: u8) -> Result<(u8, u32), BackendError> {
            self.inner.set_sdr_white_level(id, percent)
        }

        fn set_gamma_brightness(&self, id: &str, percent: u8) -> Result<(u8, u32), BackendError> {
            self.inner.set_gamma_brightness(id, percent)
        }

        fn get_vcp_feature(&self, id: &str, code: u8) -> Result<(u32, u32), BackendError> {
            self.inner.get_vcp_feature(id, code)
        }

        fn set_vcp_feature(
            &self,
            id: &str,
            code: u8,
            value: u16,
        ) -> Result<(u32, u32), BackendError> {
            self.inner.set_vcp_feature(id, code, value)
        }
    }

    struct ChannelWriter {
        tx: mpsc::Sender<String>,
        buf: String,
    }

    impl Write for ChannelWriter {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            let s = std::str::from_utf8(data)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            self.buf.push_str(s);
            while let Some(pos) = self.buf.find('\n') {
                let line = self.buf[..pos].to_string();
                self.buf.drain(..=pos);
                let _ = self.tx.send(line);
            }
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn slow_monitor_does_not_block_fast_monitor_worker_threads() {
        let mocks = MonitorInfo::mock_monitors();
        let slow_id = mocks[0].id.clone();
        let fast_id = mocks[1].id.clone();

        let stall = Duration::from_millis(500);
        let backend: Arc<dyn MonitorBackend> = Arc::new(DelayedMockBackend {
            inner: MockBackend::with_monitors(mocks),
            slow_monitor_id: slow_id.clone(),
            delay: stall,
        });

        let (resp_tx, resp_rx) = mpsc::channel::<String>();
        let writer = ChannelWriter {
            tx: resp_tx,
            buf: String::new(),
        };

        let input_lines = format!(
            "{}{}{}",
            encode_json_line(&Request::SetBrightness {
                id: slow_id.clone(),
                value: 25,
            })
            .unwrap(),
            encode_json_line(&Request::SetBrightness {
                id: fast_id.clone(),
                value: 80,
            })
            .unwrap(),
            encode_json_line(&Request::SetGammaBrightness {
                id: fast_id.clone(),
                percent: 70,
            })
            .unwrap(),
        );

        let start = Instant::now();
        let worker_thread = thread::spawn(move || {
            let cursor = io::Cursor::new(input_lines.into_bytes());
            run_worker_with_io(backend, cursor, writer).unwrap();
        });

        // First line is Response::Ready.
        let ready: Response = decode_json_line(&resp_rx.recv().unwrap()).unwrap();
        assert_eq!(ready, Response::Ready);

        // Next response must be from fast_id in well under 50ms (at least 5x faster than 500ms stall).
        let fast_resp_line = resp_rx.recv_timeout(Duration::from_millis(200)).unwrap();
        let fast_elapsed = start.elapsed();
        let fast_resp: Response = decode_json_line(&fast_resp_line).unwrap();
        assert!(
            matches!(fast_resp, Response::BrightnessUpdated { ref id, .. } if id == &fast_id),
            "expected fast monitor response first, got {fast_resp:?}"
        );
        assert!(
            fast_elapsed < Duration::from_millis(50),
            "fast monitor took {:?} while slow monitor stalled for {:?} (expected < 50ms)",
            fast_elapsed,
            stall
        );

        // Drain remaining responses and verify clean worker thread join.
        let mut saw_slow = false;
        while let Ok(line) = resp_rx.recv_timeout(Duration::from_secs(2)) {
            if let Ok(Response::BrightnessUpdated { id, value: 25, .. }) = decode_json_line(&line)
                && id == slow_id
            {
                saw_slow = true;
            }
        }
        worker_thread.join().unwrap();
        assert!(saw_slow, "slow monitor update should still complete");
    }

    #[test]
    fn worker_handles_shutdown_cleanly() {
        let backend: Arc<dyn MonitorBackend> = Arc::new(MockBackend::new());
        let (resp_tx, resp_rx) = mpsc::channel::<String>();
        let writer = ChannelWriter {
            tx: resp_tx,
            buf: String::new(),
        };
        let input = format!(
            "{}{}",
            encode_json_line(&Request::Ping).unwrap(),
            encode_json_line(&Request::Shutdown).unwrap()
        );
        run_worker_with_io(backend, io::Cursor::new(input.into_bytes()), writer).unwrap();

        let lines: Vec<Response> = resp_rx
            .try_iter()
            .map(|l| decode_json_line(&l).unwrap())
            .collect();
        assert_eq!(lines, vec![Response::Ready, Response::Pong, Response::Pong]);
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

    #[test]
    fn worker_config_disabled_ddc_vcp_override_power_off_and_closed_lid() {
        let backend = MockBackend::new();
        let initial = backend.enumerate(false);
        assert_eq!(initial.len(), 2);
        let ddc_mon = initial
            .iter()
            .find(|m| !m.is_internal)
            .expect("mock has external DDC monitor")
            .clone();

        let mut overrides = BTreeMap::new();
        overrides.insert(ddc_mon.key.clone(), 0x13);

        let cfg = tt_core::WorkerConfig {
            disabled_ddc_displays: vec![ddc_mon.key.clone()],
            user_vcp_overrides: overrides,
            ddc_power_off_value: 4,
            hide_closed_lid: true,
            lid_closed: true,
            ..Default::default()
        };
        backend.apply_config(cfg);

        let after = backend.enumerate(false);
        // Internal laptop display should be hidden when hide_closed_lid && lid_closed.
        assert!(after.iter().all(|m| !m.is_internal));

        // Disabled DDC monitor should be marked disabled and reject DDC writes,
        // while still allowing SDR white level and gamma brightness.
        let disabled_mon = after.iter().find(|m| m.id == ddc_mon.id).unwrap();
        assert!(disabled_mon.disabled);
        assert!(backend.set_brightness(&ddc_mon.id, 42).is_err());
        assert!(backend.set_vcp_feature(&ddc_mon.id, 0x12, 50).is_err());
        assert!(backend.set_sdr_white_level(&ddc_mon.id, 60).is_ok());
        assert!(backend.set_gamma_brightness(&ddc_mon.id, 70).is_ok());

        // Re-enable DDC with VCP override 0x13 and power-off value 4.
        let mut overrides2 = BTreeMap::new();
        overrides2.insert(ddc_mon.key.clone(), 0x13);
        backend.apply_config(tt_core::WorkerConfig {
            disabled_ddc_displays: Vec::new(),
            user_vcp_overrides: overrides2,
            ddc_power_off_value: 4,
            hide_closed_lid: false,
            lid_closed: false,
            ..Default::default()
        });
        let reenabled = backend.enumerate(false);
        assert_eq!(reenabled.len(), 2);
        let m_after = reenabled.iter().find(|m| m.id == ddc_mon.id).unwrap();
        assert!(!m_after.disabled);
        assert_eq!(m_after.brightness_vcp_code, Some(0x13));
        assert!(backend.set_brightness(&ddc_mon.id, 55).is_ok());
        assert_eq!(backend.set_power(&ddc_mon.id, false).unwrap(), 4);
    }

    #[test]
    fn startup_sentinel_quarantines_monitor_emits_warning_and_clear_quarantine_restores() {
        let dir = std::env::temp_dir().join(format!(
            "tt_monitor_quarantine_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sentinel = DdcSentinel::new(dir.join("ddc-unstable.json"));
        let quarantine = DdcQuarantine::new(dir.join("ddc-quarantine.json"));
        let backend = Arc::new(MockBackend::new());
        let all = backend.enumerate(false);
        let target_mon = all
            .iter()
            .find(|m| !m.is_internal)
            .expect("external DDC monitor")
            .clone();
        let healthy_mon = all
            .iter()
            .find(|m| m.is_internal)
            .expect("internal monitor")
            .clone();
        let target_id = target_mon.id.clone();
        let target_key = target_mon.key.clone();

        // Simulate a crash left over from the previous run.
        sentinel.begin(&target_id, "set_vcp").unwrap();
        assert!(sentinel.was_previous_run_unstable().is_some());

        let startup_event = process_startup_sentinel(&sentinel, &quarantine, backend.as_ref());
        assert!(startup_event.is_some());
        assert!(sentinel.was_previous_run_unstable().is_none());
        assert!(quarantine.contains(&target_id, &target_key));
        assert!(backend.is_quarantined(&target_id, &target_key));

        // Quarantined monitor rejects DDC writes while other monitors stay healthy.
        assert!(backend.set_brightness(&target_id, 50).is_err());
        assert!(backend.set_brightness(&healthy_mon.id, 65).is_ok());

        // Stream startup warning and ClearQuarantine through the JSON-line worker loop.
        let (resp_tx, resp_rx) = mpsc::channel::<String>();
        let writer = ChannelWriter {
            tx: resp_tx,
            buf: String::new(),
        };
        let input = format!(
            "{}{}",
            encode_json_line(&Request::ClearQuarantine {
                monitor_id: target_id.clone()
            })
            .unwrap(),
            encode_json_line(&Request::Shutdown).unwrap()
        );
        run_worker_with_io_and_events(
            backend.clone(),
            io::Cursor::new(input.into_bytes()),
            writer,
            startup_event.into_iter().collect(),
        )
        .unwrap();

        let msgs: Vec<tt_core::WorkerMessage> = resp_rx
            .try_iter()
            .map(|l| decode_json_line(&l).unwrap())
            .collect();
        assert!(msgs.iter().any(|m| matches!(
            m,
            tt_core::WorkerMessage::Event(Event::WorkerWarning { .. })
        )));
        assert!(!backend.is_quarantined(&target_id, &target_key));
        assert!(backend.set_brightness(&target_id, 50).is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refresh_all_retains_static_caps_and_selective_invalidation() {
        let backend = MockBackend::new();
        let initial = backend.enumerate(false);
        assert_eq!(initial.len(), 2);
        assert_eq!(backend.cached_monitor_count(), 2);
        assert_eq!(backend.discovery_count(), 0);

        // Full refresh keeps cached static capabilities for unchanged monitors.
        let refreshed = backend.refresh_all();
        assert_eq!(refreshed.len(), 2);
        assert_eq!(backend.cached_monitor_count(), 2);
        assert_eq!(backend.discovery_count(), 0);

        // Changing config for a single external monitor invalidates only that monitor.
        let ext = initial.iter().find(|m| !m.is_internal).unwrap().clone();
        let mut overrides = BTreeMap::new();
        overrides.insert(ext.key.clone(), 0x13);
        backend.apply_config(tt_core::WorkerConfig {
            user_vcp_overrides: overrides,
            ..Default::default()
        });
        let _ = backend.refresh_all();
        assert_eq!(backend.discovery_count(), 1);

        // Quarantine + clear_quarantine re-discovers only that monitor.
        backend.quarantine_monitor(&ext.id);
        assert!(backend.clear_quarantine(&ext.id));
        let _ = backend.refresh_all();
        assert_eq!(backend.discovery_count(), 2);

        // Disconnected monitors are pruned from state_cache.
        backend.remove_monitor(&ext.id);
        let after_disconnect = backend.refresh_all();
        assert_eq!(after_disconnect.len(), 1);
        assert_eq!(backend.cached_monitor_count(), 1);
    }

    #[test]
    fn fallback_input_sources_lists_common_mccs_and_deduplicates_current() {
        let std_list = fallback_input_sources(0x11);
        let codes: Vec<u16> = std_list.iter().map(|i| i.code).collect();
        assert_eq!(codes, vec![0x0F, 0x10, 0x11, 0x12, 0x1B, 0x03, 0x01]);
        assert_eq!(std_list[0].label, "DisplayPort-1");
        assert_eq!(std_list[2].label, "HDMI-1");

        // Zero active code does not append a bogus entry.
        let zero_list = fallback_input_sources(0);
        assert_eq!(zero_list.len(), 7);

        // Unknown non-zero active code is appended with its formatted label.
        let custom_list = fallback_input_sources(0x2A);
        assert_eq!(custom_list.len(), 8);
        assert_eq!(custom_list[7].code, 0x2A);
        assert_eq!(custom_list[7].label, input_code_label(0x2A));
    }

    #[test]
    fn handle_cache_insert_remove_and_prune_inactive() {
        let cache: HandleCache<usize> = HandleCache::new();
        let opens = AtomicUsize::new(0);

        // Seed handles directly (as probe_ddc_monitor does).
        cache.insert("mon1", 101);
        cache.insert("mon2", 202);
        assert_eq!(cache.len(), 2);

        // First interactive write hits seeded handle without calling open().
        let val = cache
            .with_handle(
                "mon1",
                || Ok(opens.fetch_add(1, Ordering::SeqCst) + 1),
                |h| Ok(*h),
            )
            .unwrap();
        assert_eq!(val, 101);
        assert_eq!(opens.load(Ordering::SeqCst), 0);

        // Replacing seeded handle updates the cached value.
        cache.insert("mon1", 303);
        let val2 = cache
            .with_handle(
                "mon1",
                || Ok(opens.fetch_add(1, Ordering::SeqCst) + 1),
                |h| Ok(*h),
            )
            .unwrap();
        assert_eq!(val2, 303);
        assert_eq!(opens.load(Ordering::SeqCst), 0);

        // Prune inactive evicts mon2 while keeping mon1.
        let mut active = BTreeSet::new();
        active.insert("mon1".to_string());
        cache.prune_inactive(&active);
        assert_eq!(cache.len(), 1);

        // Explicit remove evicts mon1 so next call must open().
        cache.remove("mon1");
        assert_eq!(cache.len(), 0);
        let reopened = cache
            .with_handle(
                "mon1",
                || Ok(opens.fetch_add(1, Ordering::SeqCst) + 1),
                |h| Ok(*h),
            )
            .unwrap();
        assert_eq!(reopened, 1);
        assert_eq!(opens.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn enum_mailbox_coalesces_monotonically_and_respects_shutdown_modes() {
        let mut mb = EnumMailbox::default();
        mb.push(EnumJob::Enumerate {
            include_capabilities: false,
        });
        mb.push(EnumJob::Enumerate {
            include_capabilities: true,
        });
        mb.push(EnumJob::Enumerate {
            include_capabilities: false,
        });
        assert_eq!(
            mb.pop(),
            Some(EnumJob::Enumerate {
                include_capabilities: true
            })
        );
        assert_eq!(mb.pop(), None);

        mb.push(EnumJob::RefreshAll);
        mb.push(EnumJob::Enumerate {
            include_capabilities: true,
        });
        mb.push(EnumJob::Enumerate {
            include_capabilities: false,
        });
        assert_eq!(mb.pop(), Some(EnumJob::RefreshAll));
    }

    struct SlowEnumBackend {
        inner: MockBackend,
        delay: Duration,
        calls: Mutex<Vec<&'static str>>,
    }

    impl MonitorBackend for SlowEnumBackend {
        fn enumerate(&self, include_capabilities: bool) -> Vec<MonitorInfo> {
            thread::sleep(self.delay);
            self.calls
                .lock()
                .unwrap()
                .push(if include_capabilities { "caps" } else { "fast" });
            self.inner.enumerate(include_capabilities)
        }

        fn refresh_all(&self) -> Vec<MonitorInfo> {
            thread::sleep(self.delay);
            self.calls.lock().unwrap().push("refresh");
            self.inner.refresh_all()
        }

        fn set_brightness(&self, id: &str, value: u8) -> Result<(u8, u32), BackendError> {
            self.inner.set_brightness(id, value)
        }
        fn set_contrast(&self, id: &str, value: u8) -> Result<(u8, u32, u32), BackendError> {
            self.inner.set_contrast(id, value)
        }
        fn set_volume(&self, id: &str, value: u8) -> Result<(u8, u32, u32), BackendError> {
            self.inner.set_volume(id, value)
        }
        fn set_mute(&self, id: &str, muted: bool) -> Result<u32, BackendError> {
            self.inner.set_mute(id, muted)
        }
        fn set_input(&self, id: &str, code: u16) -> Result<u32, BackendError> {
            self.inner.set_input(id, code)
        }
        fn set_power(&self, id: &str, on: bool) -> Result<u32, BackendError> {
            self.inner.set_power(id, on)
        }
        fn set_sdr_white_level(&self, id: &str, percent: u8) -> Result<(u8, u32), BackendError> {
            self.inner.set_sdr_white_level(id, percent)
        }
        fn set_gamma_brightness(&self, id: &str, percent: u8) -> Result<(u8, u32), BackendError> {
            self.inner.set_gamma_brightness(id, percent)
        }
        fn get_vcp_feature(&self, id: &str, code: u8) -> Result<(u32, u32), BackendError> {
            self.inner.get_vcp_feature(id, code)
        }
        fn set_vcp_feature(
            &self,
            id: &str,
            code: u8,
            value: u16,
        ) -> Result<(u32, u32), BackendError> {
            self.inner.set_vcp_feature(id, code, value)
        }
    }

    #[test]
    fn enum_worker_coalesces_burst_to_at_most_two_passes_with_strongest_mode() {
        let slow = Arc::new(SlowEnumBackend {
            inner: MockBackend::new(),
            delay: Duration::from_millis(60),
            calls: Mutex::new(Vec::new()),
        });
        let backend: Arc<dyn MonitorBackend> = slow.clone();
        let (resp_tx, _resp_rx) = mpsc::channel::<String>();
        let writer = ChannelWriter {
            tx: resp_tx,
            buf: String::new(),
        };

        let mut input = String::new();
        for _ in 0..4 {
            input.push_str(
                &encode_json_line(&Request::Enumerate {
                    include_capabilities: false,
                })
                .unwrap(),
            );
        }
        input.push_str(
            &encode_json_line(&Request::Enumerate {
                include_capabilities: true,
            })
            .unwrap(),
        );
        input.push_str(&encode_json_line(&Request::RefreshAll).unwrap());
        for _ in 0..4 {
            input.push_str(
                &encode_json_line(&Request::Enumerate {
                    include_capabilities: false,
                })
                .unwrap(),
            );
        }

        // EOF triggers ShutdownMode::Drain so the coalesced trailing pass completes.
        run_worker_with_io(backend, io::Cursor::new(input.into_bytes()), writer).unwrap();

        let calls = slow.calls.lock().unwrap().clone();
        assert!(
            !calls.is_empty() && calls.len() <= 2,
            "expected at most 2 coalesced passes for 10 burst requests, got {calls:?}"
        );
        assert_eq!(
            calls.last().copied(),
            Some("refresh"),
            "trailing coalesced pass must run with strongest mode RefreshAll, got {calls:?}"
        );
    }

    #[test]
    fn ddc_sentinel_guards_both_cache_miss_and_cache_hit_operations() {
        let dir = std::env::temp_dir().join(format!(
            "tt_monitor_sentinel_guard_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sentinel = DdcSentinel::new(dir.join("ddc-unstable.json"));
        let cache: HandleCache<usize> = HandleCache::new();

        // Cache miss: sentinel must be active during open AND op, then cleared on return.
        {
            let _guard = sentinel.guard("mon1", "set_brightness").unwrap();
            let res = cache
                .with_handle(
                    "mon1",
                    || {
                        assert_eq!(sentinel.active_count(), 1);
                        assert!(sentinel.was_previous_run_unstable().is_some());
                        Ok(1usize)
                    },
                    |h| {
                        assert_eq!(sentinel.active_count(), 1);
                        assert!(sentinel.was_previous_run_unstable().is_some());
                        Ok(*h)
                    },
                )
                .unwrap();
            assert_eq!(res, 1);
        }
        assert_eq!(sentinel.active_count(), 0);
        assert!(sentinel.was_previous_run_unstable().is_none());

        // Cache hit: sentinel must still be active while cached op runs, then cleared on return.
        {
            let _guard = sentinel.guard("mon1", "set_vcp_feature").unwrap();
            let res = cache
                .with_handle(
                    "mon1",
                    || panic!("cache hit must not reopen"),
                    |h| {
                        assert_eq!(sentinel.active_count(), 1);
                        let state = sentinel
                            .was_previous_run_unstable()
                            .expect("active sentinel");
                        assert_eq!(state.monitor_id, "mon1");
                        assert_eq!(state.operation, "set_vcp_feature");
                        Ok(*h)
                    },
                )
                .unwrap();
            assert_eq!(res, 1);
        }
        assert_eq!(sentinel.active_count(), 0);
        assert!(sentinel.was_previous_run_unstable().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn startup_sentinel_does_not_quarantine_when_multiple_monitors_were_active_concurrently() {
        let dir = std::env::temp_dir().join(format!(
            "tt_monitor_multi_crash_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sentinel = DdcSentinel::new(dir.join("ddc-unstable.json"));
        let quarantine = DdcQuarantine::new(dir.join("ddc-quarantine.json"));
        let backend = MockBackend::new();

        // Simulate two displays actively probing concurrently when the process crashed.
        let g1 = sentinel.guard("DISPLAY\\MON_A", "probe_ddc").unwrap();
        let g2 = sentinel.guard("DISPLAY\\MON_B", "probe_ddc").unwrap();
        std::mem::forget(g1);
        std::mem::forget(g2);

        let startup_event = process_startup_sentinel(&sentinel, &quarantine, &backend);
        assert!(
            startup_event.is_none(),
            "concurrent crash must not emit a quarantine warning"
        );
        assert!(quarantine.monitor_ids().is_empty());
        assert!(!backend.is_quarantined("DISPLAY\\MON_A", ""));
        assert!(!backend.is_quarantined("DISPLAY\\MON_B", ""));
        assert!(sentinel.active_previous_run_states().is_empty());

        let candidates = backend.sequential_probe_candidates();
        assert!(candidates.contains("DISPLAY\\MON_A"));
        assert!(candidates.contains("DISPLAY\\MON_B"));
        assert_eq!(candidates.len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mock_backend_sets_ddc_quarantined_flag_on_monitor_info() {
        let backend = MockBackend::new();
        let ext = backend
            .enumerate(false)
            .into_iter()
            .find(|m| !m.is_internal)
            .unwrap();
        assert!(!ext.ddc_quarantined);

        backend.quarantine_monitor(&ext.id);
        let after_q = backend
            .enumerate(false)
            .into_iter()
            .find(|m| m.id == ext.id)
            .unwrap();
        assert!(after_q.ddc_quarantined);
        assert!(after_q.disabled);

        assert!(backend.clear_quarantine(&ext.id));
        let after_clear = backend
            .enumerate(false)
            .into_iter()
            .find(|m| m.id == ext.id)
            .unwrap();
        assert!(!after_clear.ddc_quarantined);
        assert!(!after_clear.disabled);
    }

    #[test]
    fn monitor_state_cache_tracks_brightness_probe_state_and_clear_static_caps() {
        use backend::BrightnessProbeState;

        let cache = MonitorStateCache::new();
        cache.set_brightness_probe("mon1".to_string(), BrightnessProbeState::Vcp(0x13));
        cache.set_brightness_probe("mon2".to_string(), BrightnessProbeState::Unsupported);
        cache.upsert(
            "mon1".to_string(),
            StaticCapabilities {
                supports_contrast: true,
                discovery_complete: true,
                ..Default::default()
            },
            LiveControlState {
                contrast: 77,
                ..Default::default()
            },
        );

        assert_eq!(
            cache.brightness_probe("mon1"),
            Some(BrightnessProbeState::Vcp(0x13))
        );
        assert_eq!(
            cache.brightness_probe("mon2"),
            Some(BrightnessProbeState::Unsupported)
        );

        // clear_static_caps drops static capabilities while preserving live_state and brightness_probe.
        cache.clear_static_caps();
        let (caps, live) = cache.snapshot("mon1");
        assert!(caps.is_none());
        assert_eq!(live.unwrap().contrast, 77);
        assert_eq!(
            cache.brightness_probe("mon1"),
            Some(BrightnessProbeState::Vcp(0x13))
        );

        // prune_inactive removes disconnected monitors from brightness_probe too.
        let mut active = BTreeSet::new();
        active.insert("mon1".to_string());
        cache.prune_inactive(&active);
        assert_eq!(
            cache.brightness_probe("mon1"),
            Some(BrightnessProbeState::Vcp(0x13))
        );
        assert_eq!(cache.brightness_probe("mon2"), None);

        // invalidate and clear drop brightness_probe entries.
        cache.invalidate("mon1");
        assert_eq!(cache.brightness_probe("mon1"), None);

        cache.set_brightness_probe("mon3".to_string(), BrightnessProbeState::HighLevel);
        cache.clear();
        assert_eq!(cache.brightness_probe("mon3"), None);
    }

    #[test]
    fn handle_cache_retries_transient_io_errors_on_fresh_and_cached_handles_and_stops_on_non_transient(
    ) {
        let cache: HandleCache<usize> = HandleCache::new();
        let opens = AtomicUsize::new(0);

        // Fresh handle: fails twice with transient_io, succeeds on 3rd attempt.
        let mut fresh_attempts = 0usize;
        let val = cache
            .with_handle_backoff(
                "mon_fresh",
                Duration::ZERO,
                || Ok(opens.fetch_add(1, Ordering::SeqCst) + 1),
                |h| {
                    fresh_attempts += 1;
                    if fresh_attempts < 3 {
                        Err(BackendError::transient_io("transient I2C error"))
                    } else {
                        Ok(*h)
                    }
                },
            )
            .unwrap();
        assert_eq!(fresh_attempts, 3);
        assert_eq!(opens.load(Ordering::SeqCst), 3);
        assert_eq!(val, 3);

        // Cached handle: fails twice with transient_io, recovers on 3rd attempt.
        let mut cached_attempts = 0usize;
        let val2 = cache
            .with_handle_backoff(
                "mon_fresh",
                Duration::ZERO,
                || Ok(opens.fetch_add(1, Ordering::SeqCst) + 1),
                |h| {
                    cached_attempts += 1;
                    if cached_attempts < 3 {
                        Err(BackendError::transient_io("transient DDC framing"))
                    } else {
                        Ok(*h)
                    }
                },
            )
            .unwrap();
        assert_eq!(cached_attempts, 3);
        assert_eq!(opens.load(Ordering::SeqCst), 5);
        assert_eq!(val2, 5);

        // Non-transient unsupported error stops immediately with zero retries.
        let mut non_transient_attempts = 0usize;
        let err = cache
            .with_handle_backoff(
                "mon_fresh",
                Duration::ZERO,
                || Ok(opens.fetch_add(1, Ordering::SeqCst) + 1),
                |_| {
                    non_transient_attempts += 1;
                    Err::<usize, BackendError>(BackendError::unsupported("not supported"))
                },
            )
            .unwrap_err();
        assert_eq!(err.code, "unsupported");
        assert_eq!(non_transient_attempts, 1);
        assert_eq!(opens.load(Ordering::SeqCst), 5);
    }

    #[test]
    fn mailbox_worker_respects_drain_and_immediate_shutdown_modes() {
        #[derive(Default)]
        struct VecMailbox(VecDeque<usize>);
        impl CoalescingMailbox for VecMailbox {
            type Item = usize;
            fn push(&mut self, item: usize) {
                self.0.push_back(item);
            }
            fn pop(&mut self) -> Option<usize> {
                self.0.pop_front()
            }
        }

        // Drain mode processes all queued items before exiting.
        let processed = Arc::new(Mutex::new(Vec::new()));
        let proc_clone = processed.clone();
        let mut worker: MailboxWorker<VecMailbox> =
            MailboxWorker::spawn("test-drain".into(), "spawn test-drain", move |item| {
                proc_clone.lock().unwrap().push(item);
                true
            });
        for i in 1..=5 {
            worker.push(i);
        }
        worker.signal_stop(ShutdownMode::Drain);
        worker.join();
        assert_eq!(*processed.lock().unwrap(), vec![1, 2, 3, 4, 5]);

        // Immediate mode exits without draining remaining queued items.
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let processed_imm = Arc::new(Mutex::new(Vec::new()));
        let proc_imm_clone = processed_imm.clone();
        let mut imm_worker: MailboxWorker<VecMailbox> =
            MailboxWorker::spawn("test-imm".into(), "spawn test-imm", move |item| {
                proc_imm_clone.lock().unwrap().push(item);
                if item == 1 {
                    let _ = started_tx.send(());
                    let _ = release_rx.recv();
                }
                true
            });
        imm_worker.push(1);
        started_rx.recv().unwrap();
        imm_worker.push(2);
        imm_worker.push(3);
        imm_worker.signal_stop(ShutdownMode::Immediate);
        let _ = release_tx.send(());
        imm_worker.join();
        assert_eq!(*processed_imm.lock().unwrap(), vec![1]);
    }
}
