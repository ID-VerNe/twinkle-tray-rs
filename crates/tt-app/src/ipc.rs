use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::os::windows::process::CommandExt;

use tt_core::{decode_json_line, encode_json_line, MonitorInfo, Request, Response};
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
    BrightnessUpdated { id: String, value: u8, raw: u32 },
    Error(String),
}

pub struct IpcClient {
    tx_cmd: Mutex<Option<Sender<Request>>>,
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
            tx_cmd: Mutex::new(None),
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
        self.rx_msg
            .lock()
            .ok()
            .and_then(|rx| rx.try_recv().ok())
    }

    pub fn send(&self, req: Request) {
        if let Ok(guard) = self.tx_cmd.lock() {
            if let Some(tx) = guard.as_ref() {
                let _ = tx.send(req);
            }
        }
    }

    pub fn refresh(&self) {
        self.send(Request::RefreshAll);
    }

    pub fn set_brightness(&self, id: String, value: u8) {
        self.send(Request::SetBrightness { id, value });
    }

    pub fn set_contrast(&self, id: String, value: u8) {
        self.send(Request::SetContrast { id, value });
    }

    pub fn shutdown(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.send(Request::Shutdown);
        // Drop sender so writer thread terminates.
        if let Ok(mut guard) = self.tx_cmd.lock() {
            *guard = None;
        }
        if let Ok(mut child_guard) = self.child.lock() {
            if let Some(mut child) = child_guard.take() {
                // Give worker a brief moment to exit cleanly on Shutdown.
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
            // Worker unavailable: fall back cleanly to built-in mock monitors.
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

        let (tx_cmd, rx_cmd) = mpsc::channel::<Request>();
        if let Ok(mut guard) = self.tx_cmd.lock() {
            *guard = Some(tx_cmd.clone());
        }

        // Request initial enumeration right away.
        let _ = tx_cmd.send(Request::Enumerate {
            include_capabilities: true,
        });

        let stop_writer = self.stop_flag.clone();
        thread::Builder::new()
            .name("tt-ipc-tx".into())
            .spawn(move || {
                while !stop_writer.load(Ordering::Relaxed) {
                    match rx_cmd.recv() {
                        Ok(req) => {
                            if let Ok(line) = encode_json_line(&req) {
                                if stdin.write_all(line.as_bytes()).is_err()
                                    || stdin.flush().is_err()
                                {
                                    break;
                                }
                            }
                            if matches!(req, Request::Shutdown) {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            })
            .ok();

        let status_arc = self.status.clone();
        let pid_arc = self.worker_pid.clone();
        let stop_reader = self.stop_flag.clone();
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
                                let _ = tx_msg
                                    .send(IpcMessage::BrightnessUpdated { id, value, raw });
                                post_ipc_wakeup(notify_hwnd_val);
                            }
                            Response::Error { code: _, message } => {
                                let _ = tx_msg.send(IpcMessage::Error(message));
                                post_ipc_wakeup(notify_hwnd_val);
                            }
                        },
                        Err(_) => {
                            // Ignore non-JSON or Event lines gracefully for forward compatibility.
                        }
                    }
                }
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
