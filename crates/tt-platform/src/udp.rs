use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::pipe::{parse_pipe_line, PipeRequest};
use crate::PlatformError;

/// Default UDP port matching original Twinkle Tray remote control (`src/Utils.js`).
pub const DEFAULT_UDP_PORT: u16 = 14715;

const MAX_DATAGRAM_BYTES: usize = 16 * 1024;
const READ_TIMEOUT: Duration = Duration::from_millis(200);
const REPLY_TIMEOUT: Duration = Duration::from_secs(2);

/// Lightweight blocking UDP command server running on a dedicated `std::thread`.
///
/// Reuses `parse_pipe_line` and `PipeRequest` so the UI thread can share a
/// single command dispatcher across named pipe and UDP transports.
pub struct UdpCommandServer {
    local_addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl UdpCommandServer {
    pub fn start_default(
        port: u16,
        wakeup_hwnd: isize,
        wakeup_msg: u32,
    ) -> Result<(Self, mpsc::Receiver<PipeRequest>), PlatformError> {
        let addr = format!("127.0.0.1:{port}");
        Self::start(&addr, wakeup_hwnd, wakeup_msg)
    }

    pub fn start(
        bind_addr: &str,
        wakeup_hwnd: isize,
        wakeup_msg: u32,
    ) -> Result<(Self, mpsc::Receiver<PipeRequest>), PlatformError> {
        let socket = UdpSocket::bind(bind_addr)
            .map_err(|e| PlatformError::InvalidArgument(format!("udp bind {bind_addr}: {e}")))?;
        socket
            .set_read_timeout(Some(READ_TIMEOUT))
            .map_err(|e| PlatformError::InvalidArgument(format!("udp timeout: {e}")))?;
        let local_addr = socket
            .local_addr()
            .map_err(|e| PlatformError::InvalidArgument(format!("udp local_addr: {e}")))?;

        let (tx, rx) = mpsc::channel::<PipeRequest>();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);

        let join = thread::Builder::new()
            .name("tt-udp-server".to_string())
            .spawn(move || {
                run_udp_loop(socket, wakeup_hwnd, wakeup_msg, stop_bg, tx);
            })
            .map_err(|e| PlatformError::InvalidArgument(format!("spawn udp thread: {e}")))?;

        Ok((
            Self {
                local_addr,
                stop,
                handle: Some(join),
            },
            rx,
        ))
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Signals the background thread to exit and waits for it to join cleanly.
    pub fn shutdown(&mut self) {
        if self.stop.swap(true, Ordering::SeqCst) {
            return;
        }
        // Wake recv_from immediately with a 1-byte loopback datagram.
        if let Ok(wake) = UdpSocket::bind("127.0.0.1:0") {
            let _ = wake.send_to(&[0u8], self.local_addr);
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for UdpCommandServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_udp_loop(
    socket: UdpSocket,
    wakeup_hwnd: isize,
    wakeup_msg: u32,
    stop: Arc<AtomicBool>,
    tx: mpsc::Sender<PipeRequest>,
) {
    let mut buf = [0u8; MAX_DATAGRAM_BYTES];

    while !stop.load(Ordering::SeqCst) {
        let (len, peer) = match socket.recv_from(&mut buf) {
            Ok(pair) => pair,
            Err(err)
                if err.kind() == std::io::ErrorKind::WouldBlock
                    || err.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
                continue;
            }
        };

        if stop.load(Ordering::SeqCst) || len == 0 {
            continue;
        }

        let raw = String::from_utf8_lossy(&buf[..len]).trim().to_string();
        if raw.is_empty() {
            continue;
        }

        let reply_text = if let Some(args) = parse_pipe_line(&raw) {
            let (reply_tx, reply_rx) = mpsc::sync_channel::<String>(1);
            if tx
                .send(PipeRequest {
                    args,
                    raw,
                    reply: reply_tx,
                })
                .is_err()
            {
                break;
            }
            if wakeup_hwnd != 0 {
                unsafe {
                    let _ = PostMessageW(
                        HWND(wakeup_hwnd as *mut _),
                        wakeup_msg,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            reply_rx
                .recv_timeout(REPLY_TIMEOUT)
                .unwrap_or_else(|_| r#"{"error":"timeout"}"#.to_string())
        } else {
            r#"{"error":"invalid command"}"#.to_string()
        };

        let _ = socket.send_to(reply_text.as_bytes(), peer);
    }
}
