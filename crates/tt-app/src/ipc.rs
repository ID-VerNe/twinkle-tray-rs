use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use tt_core::{
    decode_json_line, default_logger, encode_json_line, Event, InputSource, MonitorInfo,
    MonitorType, Request, Response, WorkerConfig, WorkerMessage,
};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

pub const WM_APP_IPC: u32 = 0x8000 + 2; // WM_APP + 2
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const STDERR_TAIL_LIMIT: usize = 64;
const RESTART_WINDOW: Duration = Duration::from_secs(60);
const MAX_AUTO_RESTARTS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerStatus {
    Connecting,
    Live,
    Mock,
    Disconnected,
}

#[derive(Debug, Clone)]
pub enum IpcMessage {
    StatusChanged(WorkerStatus),
    Monitors(Vec<MonitorInfo>),
    BrightnessUpdated {
        id: String,
        value: u8,
        raw: u32,
    },
    FeatureUpdated {
        id: String,
        code: u8,
        value: u32,
        max: u32,
    },
    InputsDiscovered {
        id: String,
        inputs: Vec<InputSource>,
        current: Option<u16>,
    },
    Error {
        code: String,
        message: String,
        monitor_id: Option<String>,
    },
    WorkerWarning {
        message: String,
    },
}

/// Bounded exponential backoff tracker for automatic worker restarts
/// (up to 3 consecutive retries within a 60s window at 1s, 2s, 4s).
#[derive(Debug, Default)]
struct RestartBackoff {
    attempts: VecDeque<Instant>,
}

impl RestartBackoff {
    fn next_delay(&mut self, now: Instant) -> Option<Duration> {
        while let Some(&oldest) = self.attempts.front() {
            if now.duration_since(oldest) >= RESTART_WINDOW {
                self.attempts.pop_front();
            } else {
                break;
            }
        }
        if self.attempts.len() >= MAX_AUTO_RESTARTS {
            return None;
        }
        let attempt_index = self.attempts.len() as u32;
        self.attempts.push_back(now);
        Some(Duration::from_secs(1u64 << attempt_index))
    }

    fn reset(&mut self) {
        self.attempts.clear();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CoalesceKind {
    Brightness,
    Contrast,
    Volume,
    SdrWhiteLevel,
    GammaBrightness,
}

#[derive(Default)]
struct PendingQueue {
    /// Ordered discrete commands that must not be dropped (ApplyWorkerConfig, Enumerate, RefreshAll, Mute, Input, Power, Shutdown, ...).
    discrete: VecDeque<Request>,
    /// Coalesced latest-value buffer for continuous slider commands keyed by (monitor_id, command_kind).
    latest_sliders: BTreeMap<(String, CoalesceKind), Request>,
    /// Order of keys waiting to be flushed for fair round-robin draining across monitors.
    slider_order: VecDeque<(String, CoalesceKind)>,
    /// Per-monitor in-flight continuous slider commands mapped to their dispatch timestamp.
    in_flight: BTreeMap<String, Instant>,
    shutdown: bool,
}

const IN_FLIGHT_TIMEOUT: Duration = Duration::from_millis(1500);

fn is_continuous_slider(req: &Request) -> bool {
    matches!(
        req,
        Request::SetBrightness { .. }
            | Request::SetContrast { .. }
            | Request::SetVolume { .. }
            | Request::SetSdrWhiteLevel { .. }
            | Request::SetGammaBrightness { .. }
    )
}

fn discovery_strength(req: &Request) -> Option<u8> {
    match req {
        Request::Enumerate {
            include_capabilities: false,
        } => Some(1),
        Request::Enumerate {
            include_capabilities: true,
        } => Some(2),
        Request::RefreshAll => Some(3),
        _ => None,
    }
}

fn should_probe_startup_capabilities(monitors: &[MonitorInfo]) -> bool {
    monitors.iter().any(|m| {
        !m.is_internal
            && !m.disabled
            && m.monitor_type == MonitorType::DdcCi
            && !m.supports_contrast
            && !m.supports_volume
            && !m.supports_mute
            && !m.supports_power
            && !m.supports_input
    })
}

impl PendingQueue {
    fn push(&mut self, req: Request) {
        let key = match &req {
            Request::SetBrightness { id, .. } => Some((id.clone(), CoalesceKind::Brightness)),
            Request::SetContrast { id, .. } => Some((id.clone(), CoalesceKind::Contrast)),
            Request::SetVolume { id, .. } => Some((id.clone(), CoalesceKind::Volume)),
            Request::SetSdrWhiteLevel { id, .. } => Some((id.clone(), CoalesceKind::SdrWhiteLevel)),
            Request::SetGammaBrightness { id, .. } => {
                Some((id.clone(), CoalesceKind::GammaBrightness))
            }
            Request::Shutdown => {
                self.shutdown = true;
                self.discrete.push_back(req);
                return;
            }
            _ => None,
        };

        if let Some(k) = key {
            if !self.latest_sliders.contains_key(&k) {
                self.slider_order.push_back(k.clone());
            }
            // Overwrite any stale pending value for the same monitor + slider kind.
            self.latest_sliders.insert(k, req);
        } else {
            // Coalesce duplicate queued ApplyWorkerConfig snapshots in place so rapid
            // setting toggles keep only the latest config while preserving ordering
            // ahead of subsequent Enumerate / RefreshAll requests.
            if matches!(req, Request::ApplyWorkerConfig(_)) {
                if let Some(existing) = self
                    .discrete
                    .iter_mut()
                    .find(|r| matches!(r, Request::ApplyWorkerConfig(_)))
                {
                    *existing = req;
                    return;
                }
            }
            // Coalesce consecutive discovery requests (Enumerate / RefreshAll) using monotonic
            // strength ordering (RefreshAll > Enumerate(true) > Enumerate(false)), without
            // collapsing across intervening ApplyWorkerConfig or ClearQuarantine requests.
            if let Some(new_strength) = discovery_strength(&req) {
                if let Some(last) = self.discrete.back_mut() {
                    if let Some(prev_strength) = discovery_strength(last) {
                        if new_strength > prev_strength {
                            *last = req;
                        }
                        return;
                    }
                }
            }
            self.discrete.push_back(req);
        }
    }

    fn expire_in_flight(&mut self, now: Instant) {
        self.in_flight
            .retain(|_, since| now.duration_since(*since) < IN_FLIGHT_TIMEOUT);
    }

    fn earliest_in_flight(&self) -> Option<Instant> {
        self.in_flight.values().copied().min()
    }

    fn pop(&mut self, now: Instant) -> Option<Request> {
        // Expire any stuck per-monitor in-flight guards after safety timeout.
        self.expire_in_flight(now);

        // Always deliver Shutdown promptly.
        if let Some(pos) = self
            .discrete
            .iter()
            .position(|r| matches!(r, Request::Shutdown))
        {
            return self.discrete.remove(pos);
        }

        // Discrete commands run before continuous slider updates and are never blocked
        // by unrelated monitors' in-flight continuous slider writes.
        if let Some(req) = self.discrete.pop_front() {
            return Some(req);
        }

        // Flush at most 1 continuous slider write per monitor at a time so slow monitors
        // never head-of-line block faster monitors.
        let mut idx = 0;
        while idx < self.slider_order.len() {
            let mon_id = &self.slider_order[idx].0;
            if !self.in_flight.contains_key(mon_id) {
                let k = self.slider_order.remove(idx)?;
                if let Some(req) = self.latest_sliders.remove(&k) {
                    if is_continuous_slider(&req) {
                        self.in_flight.insert(k.0, now);
                    }
                    return Some(req);
                }
            } else {
                idx += 1;
            }
        }
        None
    }

    fn ack_in_flight(&mut self, monitor_id: Option<&str>) -> bool {
        match monitor_id {
            Some(id) => self.in_flight.remove(id).is_some(),
            None => {
                let had_any = !self.in_flight.is_empty();
                self.in_flight.clear();
                had_any
            }
        }
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.discrete.is_empty() && self.latest_sliders.is_empty()
    }
}

struct SharedOutbox {
    queue: Mutex<PendingQueue>,
    cv: Condvar,
}

impl SharedOutbox {
    fn new() -> Self {
        Self {
            queue: Mutex::new(PendingQueue::default()),
            cv: Condvar::new(),
        }
    }

    fn push(&self, req: Request) {
        if let Ok(mut q) = self.queue.lock() {
            q.push(req);
            self.cv.notify_one();
        }
    }

    fn pop_blocking(&self, stop: &AtomicBool) -> Option<Request> {
        let mut q = self.queue.lock().ok()?;
        loop {
            let now = Instant::now();
            if let Some(req) = q.pop(now) {
                return Some(req);
            }
            if stop.load(Ordering::Relaxed) || q.shutdown {
                return None;
            }
            if let Some(earliest) = q.earliest_in_flight() {
                let elapsed = now.duration_since(earliest);
                let remaining = IN_FLIGHT_TIMEOUT.saturating_sub(elapsed);
                if remaining.is_zero() {
                    q.expire_in_flight(now);
                    continue;
                }
                let (guard, _) = self.cv.wait_timeout(q, remaining).ok()?;
                q = guard;
            } else {
                q = self.cv.wait(q).ok()?;
            }
        }
    }

    fn ack_in_flight(&self, monitor_id: Option<&str>) {
        if let Ok(mut q) = self.queue.lock() {
            if q.ack_in_flight(monitor_id) {
                self.cv.notify_one();
            }
        }
    }

    fn close(&self) {
        if let Ok(mut q) = self.queue.lock() {
            q.shutdown = true;
            self.cv.notify_all();
        }
    }
}

#[derive(Clone)]
struct WorkerShared {
    outbox: Arc<Mutex<Option<Arc<SharedOutbox>>>>,
    tx_msg: Sender<IpcMessage>,
    worker_pid: Arc<AtomicU32>,
    status: Arc<Mutex<WorkerStatus>>,
    stop_flag: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    notify_hwnd: isize,
    use_mock: bool,
    latest_config: Arc<Mutex<WorkerConfig>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    backoff: Arc<Mutex<RestartBackoff>>,
    generation: Arc<AtomicU32>,
}

pub struct IpcClient {
    shared: WorkerShared,
    rx_msg: Mutex<Receiver<IpcMessage>>,
}

impl IpcClient {
    pub fn start(notify_hwnd: HWND, use_mock: bool, initial_config: WorkerConfig) -> Self {
        let (tx_msg, rx_msg) = mpsc::channel::<IpcMessage>();
        let shared = WorkerShared {
            outbox: Arc::new(Mutex::new(None)),
            tx_msg,
            worker_pid: Arc::new(AtomicU32::new(0)),
            status: Arc::new(Mutex::new(if use_mock {
                WorkerStatus::Mock
            } else {
                WorkerStatus::Connecting
            })),
            stop_flag: Arc::new(AtomicBool::new(false)),
            child: Arc::new(Mutex::new(None)),
            notify_hwnd: notify_hwnd.0 as isize,
            use_mock,
            latest_config: Arc::new(Mutex::new(initial_config)),
            stderr_tail: Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_TAIL_LIMIT))),
            backoff: Arc::new(Mutex::new(RestartBackoff::default())),
            generation: Arc::new(AtomicU32::new(0)),
        };

        spawn_worker_shared(shared.clone());
        Self {
            shared,
            rx_msg: Mutex::new(rx_msg),
        }
    }

    pub fn worker_pid(&self) -> u32 {
        self.shared.worker_pid.load(Ordering::Relaxed)
    }

    pub fn status(&self) -> WorkerStatus {
        self.shared
            .status
            .lock()
            .map(|g| *g)
            .unwrap_or(WorkerStatus::Disconnected)
    }

    pub fn recent_stderr(&self) -> Vec<String> {
        self.shared
            .stderr_tail
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn try_recv(&self) -> Option<IpcMessage> {
        self.rx_msg.lock().ok().and_then(|rx| rx.try_recv().ok())
    }

    pub fn send(&self, req: Request) {
        if let Ok(guard) = self.shared.outbox.lock() {
            if let Some(ob) = guard.as_ref() {
                ob.push(req);
            }
        }
    }

    pub fn apply_worker_config(&self, config: WorkerConfig) {
        if let Ok(mut guard) = self.shared.latest_config.lock() {
            *guard = config.clone();
        }
        self.send(Request::ApplyWorkerConfig(config));
    }

    pub fn clear_quarantine(&self, monitor_id: String) {
        self.send(Request::ClearQuarantine { monitor_id });
    }

    pub fn refresh(&self) {
        self.send(Request::Enumerate {
            include_capabilities: false,
        });
    }

    pub fn refresh_all(&self) {
        self.send(Request::RefreshAll);
    }

    pub fn probe_capabilities(&self) {
        self.send(Request::Enumerate {
            include_capabilities: true,
        });
    }

    /// Restarts the worker if it is currently disconnected (e.g. on manual Refresh,
    /// `WM_DISPLAYCHANGE`, or `WM_POWERBROADCAST`). Returns `true` if a restart was initiated.
    pub fn restart_if_disconnected(&self) -> bool {
        if self.shared.stop_flag.load(Ordering::Relaxed) {
            return false;
        }
        if self.status() != WorkerStatus::Disconnected {
            return false;
        }
        if let Ok(mut b) = self.shared.backoff.lock() {
            b.reset();
        }
        default_logger().info(
            "tt-ipc",
            "Restarting disconnected monitor worker on user/system recovery trigger",
        );
        update_status(
            &self.shared.status,
            &self.shared.tx_msg,
            self.shared.notify_hwnd,
            if self.shared.use_mock {
                WorkerStatus::Mock
            } else {
                WorkerStatus::Connecting
            },
        );
        spawn_worker_shared(self.shared.clone());
        true
    }

    pub fn set_brightness(&self, id: String, value: u8) {
        self.send(Request::SetBrightness { id, value });
    }

    pub fn set_contrast(&self, id: String, value: u8) {
        self.send(Request::SetContrast { id, value });
    }

    pub fn set_volume(&self, id: String, value: u8) {
        self.send(Request::SetVolume { id, value });
    }

    pub fn set_mute(&self, id: String, muted: bool) {
        self.send(Request::SetMute { id, muted });
    }

    pub fn set_input(&self, id: String, code: u16) {
        self.send(Request::SetInput { id, code });
    }

    pub fn set_power(&self, id: String, on: bool) {
        self.send(Request::SetPower { id, on });
    }

    pub fn set_sdr_white_level(&self, id: String, percent: u8) {
        self.send(Request::SetSdrWhiteLevel { id, percent });
    }

    pub fn set_gamma_brightness(&self, id: String, percent: u8) {
        self.send(Request::SetGammaBrightness { id, percent });
    }

    pub fn set_vcp_feature(&self, id: String, code: u8, value: u16) {
        self.send(Request::SetVcpFeature { id, code, value });
    }

    pub fn shutdown(&self) {
        self.shared.stop_flag.store(true, Ordering::SeqCst);
        self.send(Request::Shutdown);
        if let Ok(mut guard) = self.shared.outbox.lock() {
            if let Some(ob) = guard.take() {
                ob.close();
            }
        }
        if let Ok(mut child_guard) = self.shared.child.lock() {
            if let Some(mut child) = child_guard.take() {
                for _ in 0..10 {
                    if let Ok(Some(_)) = child.try_wait() {
                        self.shared.worker_pid.store(0, Ordering::Relaxed);
                        return;
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                let _ = child.kill();
                let _ = child.wait();
                self.shared.worker_pid.store(0, Ordering::Relaxed);
            }
        }
    }
}

impl Drop for IpcClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Background reaper that shuts down retiring worker handles off the UI thread.
///
/// Used by `AppState::restart_ipc` so `IpcClient::shutdown` (which may sleep up to
/// 200 ms waiting for the old child process to exit) never stalls the Win32 message loop.
pub struct WorkerReaper<T: Send + 'static> {
    tx: Option<Sender<T>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl<T: Send + 'static> WorkerReaper<T> {
    pub fn start(mut cleanup: impl FnMut(T) + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel::<T>();
        let handle = thread::Builder::new()
            .name("tt-ipc-reaper".into())
            .spawn(move || {
                while let Ok(item) = rx.recv() {
                    cleanup(item);
                }
            })
            .ok();
        Self {
            tx: Some(tx),
            handle,
        }
    }

    /// Hands `item` to the background reaper thread without blocking the caller.
    pub fn retire(&self, item: T) {
        if let Some(tx) = self.tx.as_ref() {
            let _ = tx.send(item);
        }
    }

    /// Closes the reaper channel and waits for all retired items to finish shutting down.
    pub fn shutdown(&mut self) {
        self.tx = None;
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl<T: Send + 'static> Drop for WorkerReaper<T> {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub type IpcReaper = WorkerReaper<IpcClient>;

pub fn start_ipc_reaper() -> IpcReaper {
    WorkerReaper::start(|client: IpcClient| {
        client.shutdown();
    })
}

fn spawn_worker_shared(shared: WorkerShared) {
    let generation = shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
    let exe_path = find_worker_exe();
    let notify_hwnd_val = shared.notify_hwnd;
    let use_mock = shared.use_mock;

    // Clean up any prior child handle before spawning a replacement.
    if let Ok(mut child_guard) = shared.child.lock() {
        if let Some(mut prev) = child_guard.take() {
            let _ = prev.try_wait();
        }
    }

    let spawn_result = exe_path.as_ref().and_then(|path| {
        let mut cmd = Command::new(path);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW);
        if use_mock {
            cmd.arg("--mock");
        } else {
            cmd.arg("--worker");
        }
        cmd.spawn().ok()
    });

    let Some(mut child) = spawn_result else {
        let reason = match exe_path {
            Some(path) => format!("failed to spawn monitor worker at {}", path.display()),
            None => "could not locate tt-monitor.exe next to twinkle-tray-rs.exe".to_string(),
        };
        default_logger().error("tt-ipc", &reason);

        if use_mock {
            update_status(
                &shared.status,
                &shared.tx_msg,
                notify_hwnd_val,
                WorkerStatus::Mock,
            );
            let _ = shared
                .tx_msg
                .send(IpcMessage::Monitors(MonitorInfo::mock_monitors()));
            post_ipc_wakeup(notify_hwnd_val);
        } else {
            update_status(
                &shared.status,
                &shared.tx_msg,
                notify_hwnd_val,
                WorkerStatus::Disconnected,
            );
            let _ = shared.tx_msg.send(IpcMessage::Error {
                code: "worker_spawn_failed".to_string(),
                message: "Display control worker could not be started.".to_string(),
                monitor_id: None,
            });
            post_ipc_wakeup(notify_hwnd_val);
        }
        return;
    };

    let pid = child.id();
    shared.worker_pid.store(pid, Ordering::Relaxed);
    default_logger().info(
        "tt-ipc",
        &format!("Spawned tt-monitor worker pid={pid} mock={use_mock} gen={generation}"),
    );

    let Some(mut stdin) = child.stdin.take() else {
        default_logger().error("tt-ipc", "Worker stdin pipe unavailable");
        update_status(
            &shared.status,
            &shared.tx_msg,
            notify_hwnd_val,
            WorkerStatus::Disconnected,
        );
        return;
    };
    let Some(stdout) = child.stdout.take() else {
        default_logger().error("tt-ipc", "Worker stdout pipe unavailable");
        update_status(
            &shared.status,
            &shared.tx_msg,
            notify_hwnd_val,
            WorkerStatus::Disconnected,
        );
        return;
    };
    let stderr_opt = child.stderr.take();

    if let Ok(mut guard) = shared.child.lock() {
        *guard = Some(child);
    }

    let outbox = Arc::new(SharedOutbox::new());
    if let Ok(mut guard) = shared.outbox.lock() {
        if let Some(prev_ob) = guard.replace(outbox.clone()) {
            prev_ob.close();
        }
    }

    // Queue ApplyWorkerConfig ahead of the first Enumerate on every launch and restart.
    let initial_cfg = shared
        .latest_config
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    outbox.push(Request::ApplyWorkerConfig(initial_cfg));
    outbox.push(Request::Enumerate {
        include_capabilities: false,
    });

    // Dedicated stderr reader thread (deadlock-free) writing to rotating log + bounded ring buffer.
    if let Some(stderr) = stderr_opt {
        let stderr_tail = shared.stderr_tail.clone();
        let stop_err = shared.stop_flag.clone();
        thread::Builder::new()
            .name("tt-ipc-err".into())
            .spawn(move || {
                let reader = BufReader::new(stderr);
                for line in reader.lines() {
                    if stop_err.load(Ordering::Relaxed) {
                        break;
                    }
                    let Ok(line) = line else {
                        break;
                    };
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    default_logger().warn("tt-monitor-stderr", trimmed);
                    if let Ok(mut tail) = stderr_tail.lock() {
                        if tail.len() >= STDERR_TAIL_LIMIT {
                            tail.pop_front();
                        }
                        tail.push_back(trimmed.to_string());
                    }
                }
            })
            .ok();
    }

    let stop_writer = shared.stop_flag.clone();
    let outbox_writer = outbox.clone();
    thread::Builder::new()
        .name("tt-ipc-tx".into())
        .spawn(move || {
            while let Some(req) = outbox_writer.pop_blocking(&stop_writer) {
                if let Ok(line) = encode_json_line(&req) {
                    if stdin.write_all(line.as_bytes()).is_err() || stdin.flush().is_err() {
                        break;
                    }
                }
                if matches!(req, Request::Shutdown) {
                    break;
                }
            }
        })
        .ok();

    let rx_shared = shared.clone();
    let outbox_reader = outbox.clone();
    thread::Builder::new()
        .name("tt-ipc-rx".into())
        .spawn(move || {
            let reader = BufReader::new(stdout);
            let mut got_monitors = false;
            for line in reader.lines() {
                if rx_shared.stop_flag.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(line) = line else {
                    break;
                };
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match decode_json_line::<WorkerMessage>(trimmed) {
                    Ok(WorkerMessage::Response(resp)) => match resp {
                        Response::Ready => {
                            let new_status = if use_mock {
                                WorkerStatus::Mock
                            } else {
                                WorkerStatus::Live
                            };
                            update_status(
                                &rx_shared.status,
                                &rx_shared.tx_msg,
                                notify_hwnd_val,
                                new_status,
                            );
                        }
                        Response::Pong => {}
                        Response::Monitors(monitors) => {
                            let is_first_monitors = !got_monitors;
                            got_monitors = true;
                            if is_first_monitors
                                && !use_mock
                                && should_probe_startup_capabilities(&monitors)
                            {
                                outbox_reader.push(Request::Enumerate {
                                    include_capabilities: true,
                                });
                            }
                            let new_status = if use_mock {
                                WorkerStatus::Mock
                            } else {
                                WorkerStatus::Live
                            };
                            update_status(
                                &rx_shared.status,
                                &rx_shared.tx_msg,
                                notify_hwnd_val,
                                new_status,
                            );
                            let _ = rx_shared.tx_msg.send(IpcMessage::Monitors(monitors));
                            post_ipc_wakeup(notify_hwnd_val);
                        }
                        Response::BrightnessUpdated { id, value, raw } => {
                            outbox_reader.ack_in_flight(Some(&id));
                            let _ = rx_shared
                                .tx_msg
                                .send(IpcMessage::BrightnessUpdated { id, value, raw });
                            post_ipc_wakeup(notify_hwnd_val);
                        }
                        Response::FeatureUpdated {
                            id,
                            code,
                            value,
                            max,
                        } => {
                            outbox_reader.ack_in_flight(Some(&id));
                            let _ = rx_shared.tx_msg.send(IpcMessage::FeatureUpdated {
                                id,
                                code,
                                value,
                                max,
                            });
                            post_ipc_wakeup(notify_hwnd_val);
                        }
                        Response::InputsDiscovered {
                            id,
                            inputs,
                            current,
                        } => {
                            let _ = rx_shared.tx_msg.send(IpcMessage::InputsDiscovered {
                                id,
                                inputs,
                                current,
                            });
                            post_ipc_wakeup(notify_hwnd_val);
                        }
                        Response::Error {
                            code,
                            message,
                            monitor_id,
                        } => {
                            outbox_reader.ack_in_flight(monitor_id.as_deref());
                            default_logger().warn(
                                "tt-ipc",
                                &format!(
                                    "Worker error code={code} monitor={:?}: {message}",
                                    monitor_id
                                ),
                            );
                            let _ = rx_shared.tx_msg.send(IpcMessage::Error {
                                code,
                                message,
                                monitor_id,
                            });
                            post_ipc_wakeup(notify_hwnd_val);
                        }
                    },
                    Ok(WorkerMessage::Event(ev)) => match ev {
                        Event::WorkerWarning { message } => {
                            default_logger().warn("tt-ipc", &format!("Worker warning: {message}"));
                            let _ = rx_shared
                                .tx_msg
                                .send(IpcMessage::WorkerWarning { message });
                            post_ipc_wakeup(notify_hwnd_val);
                        }
                        Event::DisplayChanged => {
                            outbox_reader.push(Request::Enumerate {
                                include_capabilities: false,
                            });
                        }
                        Event::MonitorUpdated(_) => {}
                    },
                    Err(err) => {
                        default_logger().warn(
                            "tt-ipc",
                            &format!("Failed to decode worker stdout line: {err}"),
                        );
                    }
                }
            }

            outbox_reader.ack_in_flight(None);
            outbox_reader.close();
            rx_shared.worker_pid.store(0, Ordering::Relaxed);

            if rx_shared.stop_flag.load(Ordering::Relaxed)
                || rx_shared.generation.load(Ordering::SeqCst) != generation
            {
                return;
            }

            default_logger().warn(
                "tt-ipc",
                &format!(
                    "Monitor worker exited unexpectedly (gen={generation}, got_monitors={got_monitors})"
                ),
            );

            if use_mock {
                update_status(
                    &rx_shared.status,
                    &rx_shared.tx_msg,
                    notify_hwnd_val,
                    WorkerStatus::Mock,
                );
                if !got_monitors {
                    let _ = rx_shared
                        .tx_msg
                        .send(IpcMessage::Monitors(MonitorInfo::mock_monitors()));
                    post_ipc_wakeup(notify_hwnd_val);
                }
                return;
            }

            // Live mode: NEVER inject mock monitors on crash/exit. Attempt bounded auto-restart.
            let next_delay = rx_shared
                .backoff
                .lock()
                .ok()
                .and_then(|mut b| b.next_delay(Instant::now()));

            if let Some(delay) = next_delay {
                default_logger().info(
                    "tt-ipc",
                    &format!("Scheduling automatic worker restart in {}s", delay.as_secs()),
                );
                update_status(
                    &rx_shared.status,
                    &rx_shared.tx_msg,
                    notify_hwnd_val,
                    WorkerStatus::Connecting,
                );
                let _ = rx_shared.tx_msg.send(IpcMessage::WorkerWarning {
                    message: format!(
                        "Display control worker exited unexpectedly. Reconnecting in {}s...",
                        delay.as_secs()
                    ),
                });
                post_ipc_wakeup(notify_hwnd_val);

                let deadline = Instant::now() + delay;
                while Instant::now() < deadline {
                    if rx_shared.stop_flag.load(Ordering::Relaxed)
                        || rx_shared.generation.load(Ordering::SeqCst) != generation
                    {
                        return;
                    }
                    thread::sleep(Duration::from_millis(100));
                }

                if !rx_shared.stop_flag.load(Ordering::Relaxed)
                    && rx_shared.generation.load(Ordering::SeqCst) == generation
                {
                    spawn_worker_shared(rx_shared);
                }
            } else {
                default_logger().error(
                    "tt-ipc",
                    "Automatic worker restart budget exhausted; staying disconnected until manual recovery",
                );
                update_status(
                    &rx_shared.status,
                    &rx_shared.tx_msg,
                    notify_hwnd_val,
                    WorkerStatus::Disconnected,
                );
                let _ = rx_shared.tx_msg.send(IpcMessage::Error {
                    code: "worker_disconnected".to_string(),
                    message: "Display control is offline after repeated worker exits. Click Retry to reconnect."
                        .to_string(),
                    monitor_id: None,
                });
                post_ipc_wakeup(notify_hwnd_val);
            }
        })
        .ok();
}

fn update_status(
    status_arc: &Arc<Mutex<WorkerStatus>>,
    tx_msg: &Sender<IpcMessage>,
    hwnd_val: isize,
    new_status: WorkerStatus,
) {
    if let Ok(mut guard) = status_arc.lock() {
        if *guard == new_status {
            return;
        }
        *guard = new_status;
    }
    let _ = tx_msg.send(IpcMessage::StatusChanged(new_status));
    post_ipc_wakeup(hwnd_val);
}

fn post_ipc_wakeup(hwnd_val: isize) {
    if hwnd_val != 0 {
        unsafe {
            let _ = PostMessageW(HWND(hwnd_val as *mut _), WM_APP_IPC, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn find_worker_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let candidate = dir.join("tt-monitor.exe");
    if candidate.exists() {
        Some(candidate)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_continuous_slider_updates_keeping_latest() {
        let mut q = PendingQueue::default();
        let now = Instant::now();
        for v in [10u8, 20, 30, 40, 77] {
            q.push(Request::SetBrightness {
                id: "mon1".into(),
                value: v,
            });
        }
        q.push(Request::SetBrightness {
            id: "mon2".into(),
            value: 55,
        });
        assert!(!q.is_empty());
        let first = q.pop(now).unwrap();
        assert!(matches!(first, Request::SetBrightness { id, value: 77 } if id == "mon1"));

        // Per-monitor backpressure: mon2 is NOT blocked while mon1 is in flight.
        let second = q.pop(now).unwrap();
        assert!(matches!(second, Request::SetBrightness { id, value: 55 } if id == "mon2"));

        // A second slider update for mon1 IS throttled while mon1 is still in flight.
        q.push(Request::SetBrightness {
            id: "mon1".into(),
            value: 88,
        });
        assert!(q.pop(now).is_none());

        // Acknowledging mon2 must NOT unblock mon1.
        q.ack_in_flight(Some("mon2"));
        assert!(q.pop(now).is_none());

        // Acknowledging mon1 immediately releases mon1's queued update.
        q.ack_in_flight(Some("mon1"));
        let third = q.pop(now).unwrap();
        assert!(matches!(third, Request::SetBrightness { id, value: 88 } if id == "mon1"));
        q.ack_in_flight(Some("mon1"));
        assert!(q.pop(now).is_none());
    }

    #[test]
    fn per_monitor_in_flight_does_not_block_discrete_and_expires_independently() {
        let mut q = PendingQueue::default();
        let t0 = Instant::now();
        q.push(Request::SetBrightness {
            id: "mon1".into(),
            value: 30,
        });
        let first = q.pop(t0).unwrap();
        assert!(matches!(first, Request::SetBrightness { id, value: 30 } if id == "mon1"));

        // Queue another slider for mon1 and a discrete command for mon2.
        q.push(Request::SetBrightness {
            id: "mon1".into(),
            value: 60,
        });
        q.push(Request::SetMute {
            id: "mon2".into(),
            muted: true,
        });

        // Discrete command for mon2 is immediately dispatched despite mon1 being in flight.
        let discrete = q.pop(t0).unwrap();
        assert!(matches!(discrete, Request::SetMute { id, muted: true } if id == "mon2"));

        // mon1's next slider is still throttled before IN_FLIGHT_TIMEOUT.
        let t_mid = t0 + Duration::from_millis(500);
        q.push(Request::SetBrightness {
            id: "mon2".into(),
            value: 45,
        });
        let mon2_slider = q.pop(t_mid).unwrap();
        assert!(matches!(mon2_slider, Request::SetBrightness { id, value: 45 } if id == "mon2"));
        assert!(q.pop(t_mid).is_none());

        // Once mon1 times out, mon1 is released while mon2 remains in flight.
        let t_after_mon1 = t0 + IN_FLIGHT_TIMEOUT;
        q.push(Request::SetBrightness {
            id: "mon2".into(),
            value: 90,
        });
        let mon1_next = q.pop(t_after_mon1).unwrap();
        assert!(matches!(mon1_next, Request::SetBrightness { id, value: 60 } if id == "mon1"));
        assert!(q.pop(t_after_mon1).is_none());
    }

    #[test]
    fn discrete_commands_precede_sliders_and_shutdown_is_last() {
        let mut q = PendingQueue::default();
        let now = Instant::now();
        q.push(Request::SetBrightness {
            id: "mon1".into(),
            value: 42,
        });
        q.push(Request::SetMute {
            id: "mon1".into(),
            muted: true,
        });
        assert!(matches!(
            q.pop(now),
            Some(Request::SetMute { muted: true, .. })
        ));
        assert!(matches!(
            q.pop(now),
            Some(Request::SetBrightness { value: 42, .. })
        ));
        // Shutdown bypasses in-flight backpressure immediately.
        q.push(Request::Shutdown);
        assert!(matches!(q.pop(now), Some(Request::Shutdown)));
    }

    #[test]
    fn apply_worker_config_precedes_enumerate_and_coalesces_updates() {
        let mut q = PendingQueue::default();
        let now = Instant::now();
        let cfg1 = WorkerConfig {
            ddc_power_off_value: 4,
            hide_closed_lid: false,
            ..WorkerConfig::default()
        };
        let cfg2 = WorkerConfig {
            ddc_power_off_value: 3,
            hide_closed_lid: true,
            ..WorkerConfig::default()
        };
        q.push(Request::ApplyWorkerConfig(cfg1));
        q.push(Request::Enumerate {
            include_capabilities: false,
        });
        // Rapid second ApplyWorkerConfig must coalesce into the slot ahead of Enumerate.
        q.push(Request::ApplyWorkerConfig(cfg2.clone()));

        assert_eq!(q.pop(now), Some(Request::ApplyWorkerConfig(cfg2)));
        assert_eq!(
            q.pop(now),
            Some(Request::Enumerate {
                include_capabilities: false
            })
        );
        assert!(q.is_empty());
    }

    #[test]
    fn restart_backoff_enforces_exponential_delays_and_60s_cap() {
        let mut b = RestartBackoff::default();
        let t0 = Instant::now();
        assert_eq!(b.next_delay(t0), Some(Duration::from_secs(1)));
        assert_eq!(
            b.next_delay(t0 + Duration::from_secs(2)),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            b.next_delay(t0 + Duration::from_secs(5)),
            Some(Duration::from_secs(4))
        );
        // 4th attempt within 60s window is rejected.
        assert_eq!(b.next_delay(t0 + Duration::from_secs(10)), None);
        // After the 60s window expires, retries are allowed again.
        assert_eq!(
            b.next_delay(t0 + Duration::from_secs(61)),
            Some(Duration::from_secs(4))
        );
        // Manual reset restores full budget immediately.
        b.reset();
        assert_eq!(
            b.next_delay(t0 + Duration::from_secs(62)),
            Some(Duration::from_secs(1))
        );
    }

    #[test]
    fn worker_reaper_retires_slow_workers_without_blocking_caller() {
        let retired = Arc::new(AtomicU32::new(0));
        let retired_bg = retired.clone();
        let mut reaper = WorkerReaper::start(move |delay_ms: u64| {
            thread::sleep(Duration::from_millis(delay_ms));
            retired_bg.fetch_add(1, Ordering::SeqCst);
        });

        let start = Instant::now();
        reaper.retire(60);
        reaper.retire(60);
        // Caller must return immediately rather than sleeping 120 ms.
        assert!(
            start.elapsed() < Duration::from_millis(30),
            "retire must be non-blocking"
        );

        reaper.shutdown();
        assert_eq!(retired.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn pending_queue_coalesces_consecutive_discovery_requests_monotonically() {
        let mut q = PendingQueue::default();
        let now = Instant::now();

        q.push(Request::Enumerate {
            include_capabilities: false,
        });
        q.push(Request::Enumerate {
            include_capabilities: true,
        });
        q.push(Request::Enumerate {
            include_capabilities: false,
        });
        assert_eq!(
            q.pop(now),
            Some(Request::Enumerate {
                include_capabilities: true
            })
        );
        assert!(q.is_empty());

        q.push(Request::Enumerate {
            include_capabilities: true,
        });
        q.push(Request::RefreshAll);
        q.push(Request::Enumerate {
            include_capabilities: true,
        });
        q.push(Request::Enumerate {
            include_capabilities: false,
        });
        assert_eq!(q.pop(now), Some(Request::RefreshAll));
        assert!(q.is_empty());
    }

    #[test]
    fn pending_queue_does_not_coalesce_discovery_across_config_or_quarantine() {
        let mut q = PendingQueue::default();
        let now = Instant::now();
        let cfg = WorkerConfig {
            hide_closed_lid: true,
            ..Default::default()
        };

        q.push(Request::Enumerate {
            include_capabilities: false,
        });
        q.push(Request::ApplyWorkerConfig(cfg.clone()));
        q.push(Request::Enumerate {
            include_capabilities: true,
        });
        q.push(Request::ClearQuarantine {
            monitor_id: "mon1".into(),
        });
        q.push(Request::Enumerate {
            include_capabilities: false,
        });

        assert_eq!(
            q.pop(now),
            Some(Request::Enumerate {
                include_capabilities: false
            })
        );
        assert_eq!(q.pop(now), Some(Request::ApplyWorkerConfig(cfg)));
        assert_eq!(
            q.pop(now),
            Some(Request::Enumerate {
                include_capabilities: true
            })
        );
        assert_eq!(
            q.pop(now),
            Some(Request::ClearQuarantine {
                monitor_id: "mon1".into()
            })
        );
        assert_eq!(
            q.pop(now),
            Some(Request::Enumerate {
                include_capabilities: false
            })
        );
        assert!(q.is_empty());
    }

    #[test]
    fn startup_capability_probe_targets_only_cold_external_ddcci_monitors() {
        let internal_wmi = MonitorInfo {
            id: "int1".into(),
            is_internal: true,
            monitor_type: MonitorType::Wmi,
            ..Default::default()
        };
        assert!(!should_probe_startup_capabilities(std::slice::from_ref(
            &internal_wmi
        )));

        let cold_ddc = MonitorInfo {
            id: "ext1".into(),
            is_internal: false,
            disabled: false,
            monitor_type: MonitorType::DdcCi,
            ..Default::default()
        };
        assert!(should_probe_startup_capabilities(&[
            internal_wmi.clone(),
            cold_ddc.clone()
        ]));

        let populated_ddc = MonitorInfo {
            supports_contrast: true,
            ..cold_ddc.clone()
        };
        assert!(!should_probe_startup_capabilities(&[
            internal_wmi.clone(),
            populated_ddc
        ]));

        let disabled_ddc = MonitorInfo {
            disabled: true,
            ..cold_ddc
        };
        assert!(!should_probe_startup_capabilities(&[
            internal_wmi,
            disabled_ddc
        ]));
    }
}
