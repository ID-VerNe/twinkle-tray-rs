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
                    if let Ok(resp) = decode_json_line::<Response>(trimmed) {
                        match resp {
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
                                outbox_reader.ack_in_flight(Some(&id));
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
                                outbox_reader.ack_in_flight(Some(&id));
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
                            Response::Error {
                                code: _,
                                message,
                                monitor_id,
                            } => {
                                outbox_reader.ack_in_flight(monitor_id.as_deref());
                                let _ = tx_msg.send(IpcMessage::Error(message));
                                post_ipc_wakeup(notify_hwnd_val);
                            }
                        }
                    }
                }
                outbox_reader.ack_in_flight(None);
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
}
