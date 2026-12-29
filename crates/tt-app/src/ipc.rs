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

use tt_core::{decode_json_line, encode_json_line, InputSource, MonitorInfo, Request, Response};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

pub const WM_APP_IPC: u32 = 0x8000 + 2; // WM_APP + 2
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerStatus {
    Connecting,
    Live,
    Mock,
    Disconnected,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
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
    Error(String),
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
    /// Ordered discrete commands that must not be dropped (Enumerate, RefreshAll, Mute, Input, Power, Shutdown, ...).
    discrete: VecDeque<Request>,
    /// Coalesced latest-value buffer for continuous slider commands keyed by (monitor_id, command_kind).
    latest_sliders: BTreeMap<(String, CoalesceKind), Request>,
    /// Order of keys waiting to be flushed for fair round-robin draining across monitors.
    slider_order: VecDeque<(String, CoalesceKind)>,
    /// True while a continuous slider command is in flight inside `tt-monitor` (max 1 at a time).
    in_flight: bool,
    in_flight_since: Option<Instant>,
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
            // Also avoid stacking duplicate RefreshAll / Enumerate requests while one is already queued.
            if matches!(req, Request::RefreshAll)
                && self
                    .discrete
                    .iter()
                    .any(|r| matches!(r, Request::RefreshAll))
            {
                return;
            }
            self.discrete.push_back(req);
        }
    }

    fn pop(&mut self, now: Instant) -> Option<Request> {
        // Expire stuck in-flight guard after safety timeout.
        if self.in_flight {
            if let Some(since) = self.in_flight_since {
                if now.duration_since(since) >= IN_FLIGHT_TIMEOUT {
                    self.in_flight = false;
                    self.in_flight_since = None;
                }
            }
        }
        // Always deliver Shutdown promptly.
        if let Some(pos) = self
            .discrete
            .iter()
            .position(|r| matches!(r, Request::Shutdown))
        {
            return self.discrete.remove(pos);
        }
        // Discrete commands run before continuous slider updates.
        if !self.discrete.is_empty() && !self.in_flight {
            return self.discrete.pop_front();
        }
        // Flush at most 1 continuous slider write at a time so OS pipe buffer never piles up.
        if !self.in_flight {
            while let Some(k) = self.slider_order.pop_front() {
                if let Some(req) = self.latest_sliders.remove(&k) {
                    if is_continuous_slider(&req) {
                        self.in_flight = true;
                        self.in_flight_since = Some(now);
                    }
                    return Some(req);
                }
            }
        }
        None
    }

    fn ack_in_flight(&mut self) {
        self.in_flight = false;
        self.in_flight_since = None;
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
            if q.in_flight {
                let elapsed = q
                    .in_flight_since
                    .map(|s| now.duration_since(s))
                    .unwrap_or(Duration::ZERO);
                let remaining = IN_FLIGHT_TIMEOUT.saturating_sub(elapsed);
                if remaining.is_zero() {
                    q.ack_in_flight();
                    continue;
                }
                let (guard, _) = self.cv.wait_timeout(q, remaining).ok()?;
                q = guard;
            } else {
                q = self.cv.wait(q).ok()?;
            }
        }
    }

    fn ack_in_flight(&self) {
        if let Ok(mut q) = self.queue.lock() {
            if q.in_flight {
                q.ack_in_flight();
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

pub struct IpcClient {
    outbox: Mutex<Option<Arc<SharedOutbox>>>,
    rx_msg: Mutex<Receiver<IpcMessage>>,
    worker_pid: Arc<AtomicU32>,
    status: Arc<Mutex<WorkerStatus>>,
    stop_flag: Arc<AtomicBool>,
    child: Mutex<Option<Child>>,
    notify_hwnd: isize,
}

impl IpcClient {
    pub fn start(notify_hwnd: HWND, use_mock: bool) -> Self {
        let (tx_msg, rx_msg) = mpsc::channel::<IpcMessage>();
        let worker_pid = Arc::new(AtomicU32::new(0));
        let status = Arc::new(Mutex::new(if use_mock {
            WorkerStatus::Mock
        } else {
            WorkerStatus::Connecting
        }));
        let stop_flag = Arc::new(AtomicBool::new(false));

        let client = Self {
            outbox: Mutex::new(None),
            rx_msg: Mutex::new(rx_msg),
            worker_pid,
            status,
            stop_flag,
            child: Mutex::new(None),
            notify_hwnd: notify_hwnd.0 as isize,
        };

        client.spawn_worker(use_mock, tx_msg);
        client
    }

    pub fn worker_pid(&self) -> u32 {
        self.worker_pid.load(Ordering::Relaxed)
    }

    pub fn try_recv(&self) -> Option<IpcMessage> {
        self.rx_msg.lock().ok().and_then(|rx| rx.try_recv().ok())
    }

    pub fn send(&self, req: Request) {
        if let Ok(guard) = self.outbox.lock() {
            if let Some(ob) = guard.as_ref() {
                ob.push(req);
            }
        }
    }

    pub fn refresh(&self) {
        self.send(Request::Enumerate {
            include_capabilities: false,
        });
    }

    pub fn probe_capabilities(&self) {
        self.send(Request::Enumerate {
            include_capabilities: true,
        });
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

    #[allow(dead_code)]
    pub fn set_gamma_brightness(&self, id: String, percent: u8) {
        self.send(Request::SetGammaBrightness { id, percent });
    }

    pub fn set_vcp_feature(&self, id: String, code: u8, value: u16) {
        self.send(Request::SetVcpFeature { id, code, value });
    }

    pub fn shutdown(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.send(Request::Shutdown);
        if let Ok(mut guard) = self.outbox.lock() {
            if let Some(ob) = guard.take() {
                ob.close();
            }
        }
        if let Ok(mut child_guard) = self.child.lock() {
            if let Some(mut child) = child_guard.take() {
                for _ in 0..10 {
                    if let Ok(Some(_)) = child.try_wait() {
                        self.worker_pid.store(0, Ordering::Relaxed);
                        return;
                    }
                    thread::sleep(std::time::Duration::from_millis(20));
                }
                let _ = child.kill();
                let _ = child.wait();
                self.worker_pid.store(0, Ordering::Relaxed);
            }
        }
    }

    fn spawn_worker(&self, use_mock: bool, tx_msg: Sender<IpcMessage>) {
        let exe_path = find_worker_exe();
        let notify_hwnd_val = self.notify_hwnd;

        let spawn_result = exe_path.and_then(|path| {
            let mut cmd = Command::new(path);
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW);
            if use_mock {
                cmd.arg("--mock");
            } else {
                cmd.arg("--worker");
            }
            cmd.spawn().ok()
        });

        let Some(mut child) = spawn_result else {
            let fallback_status = if use_mock {
                WorkerStatus::Mock
            } else {
                WorkerStatus::Disconnected
            };
            self.set_status(&tx_msg, notify_hwnd_val, fallback_status);
            let _ = tx_msg.send(IpcMessage::Monitors(MonitorInfo::mock_monitors()));
            post_ipc_wakeup(notify_hwnd_val);
            return;
        };

        self.worker_pid.store(child.id(), Ordering::Relaxed);
        let Some(mut stdin) = child.stdin.take() else {
            self.set_status(&tx_msg, notify_hwnd_val, WorkerStatus::Disconnected);
            return;
        };
        let Some(stdout) = child.stdout.take() else {
            self.set_status(&tx_msg, notify_hwnd_val, WorkerStatus::Disconnected);
            return;
        };

        if let Ok(mut guard) = self.child.lock() {
            *guard = Some(child);
        }

        let outbox = Arc::new(SharedOutbox::new());
        if let Ok(mut guard) = self.outbox.lock() {
            *guard = Some(outbox.clone());
        }

        // Fast startup enumeration first so brightness sliders are live immediately.
        outbox.push(Request::Enumerate {
            include_capabilities: false,
        });

        let stop_writer = self.stop_flag.clone();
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

        let status_arc = self.status.clone();
        let pid_arc = self.worker_pid.clone();
        let stop_reader = self.stop_flag.clone();
        let outbox_reader = outbox.clone();
        thread::Builder::new()
            .name("tt-ipc-rx".into())
            .spawn(move || {
                let reader = BufReader::new(stdout);
                let mut got_monitors = false;
                for line in reader.lines() {
                    if stop_reader.load(Ordering::Relaxed) {
                        break;
                    }
                    let Ok(line) = line else {
                        break;
                    };
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    match decode_json_line::<Response>(trimmed) {
                        Ok(resp) => match resp {
                            Response::Ready => {
                                let new_status = if use_mock {
                                    WorkerStatus::Mock
                                } else {
                                    WorkerStatus::Live
                                };
                                update_status(&status_arc, &tx_msg, notify_hwnd_val, new_status);
                            }
                            Response::Pong => {}
                            Response::Monitors(monitors) => {
                                got_monitors = true;
                                outbox_reader.ack_in_flight();
                                let new_status = if use_mock {
                                    WorkerStatus::Mock
                                } else {
                                    WorkerStatus::Live
                                };
                                update_status(&status_arc, &tx_msg, notify_hwnd_val, new_status);
                                let _ = tx_msg.send(IpcMessage::Monitors(monitors));
                                post_ipc_wakeup(notify_hwnd_val);
                            }
                            Response::BrightnessUpdated { id, value, raw } => {
                                outbox_reader.ack_in_flight();
                                let _ =
                                    tx_msg.send(IpcMessage::BrightnessUpdated { id, value, raw });
                                post_ipc_wakeup(notify_hwnd_val);
                            }
                            Response::FeatureUpdated {
                                id,
                                code,
                                value,
                                max,
                            } => {
                                outbox_reader.ack_in_flight();
                                let _ = tx_msg.send(IpcMessage::FeatureUpdated {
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
                                let _ = tx_msg.send(IpcMessage::InputsDiscovered {
                                    id,
                                    inputs,
                                    current,
                                });
                                post_ipc_wakeup(notify_hwnd_val);
                            }
                            Response::Error { code: _, message } => {
                                outbox_reader.ack_in_flight();
                                let _ = tx_msg.send(IpcMessage::Error(message));
                                post_ipc_wakeup(notify_hwnd_val);
                            }
                        },
                        Err(_) => {}
                    }
                }
                outbox_reader.ack_in_flight();
                pid_arc.store(0, Ordering::Relaxed);
                if !stop_reader.load(Ordering::Relaxed) {
                    update_status(
                        &status_arc,
                        &tx_msg,
                        notify_hwnd_val,
                        if use_mock {
                            WorkerStatus::Mock
                        } else {
                            WorkerStatus::Disconnected
                        },
                    );
                    if !got_monitors {
                        let _ = tx_msg.send(IpcMessage::Monitors(MonitorInfo::mock_monitors()));
                        post_ipc_wakeup(notify_hwnd_val);
                    }
                }
            })
            .ok();
    }

    fn set_status(&self, tx_msg: &Sender<IpcMessage>, hwnd_val: isize, new_status: WorkerStatus) {
        update_status(&self.status, tx_msg, hwnd_val, new_status);
    }
}

impl Drop for IpcClient {
    fn drop(&mut self) {
        self.shutdown();
    }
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

fn find_worker_exe() -> Option<PathBuf> {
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
        // Backpressure: while first slider write is in flight, second must wait.
        assert!(q.pop(now).is_none());
        // Once acked, latest value for mon2 is immediately released.
        q.ack_in_flight();
        let second = q.pop(now).unwrap();
        assert!(matches!(second, Request::SetBrightness { id, value: 55 } if id == "mon2"));
        q.ack_in_flight();
        assert!(q.pop(now).is_none());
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
}
