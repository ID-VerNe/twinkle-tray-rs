use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::Value;

use crate::pipe::{dispatch_ipc_line, PipeRequest};
use crate::PlatformError;

/// Default UDP port matching original Twinkle Tray remote control (`src/Utils.js`).
pub const DEFAULT_UDP_PORT: u16 = 14715;

const MAX_DATAGRAM_BYTES: usize = 16 * 1024;
const MAX_TOKEN_BYTES: usize = 512;

/// Lightweight blocking UDP command server running on a dedicated `std::thread`.
///
/// Reuses `dispatch_ipc_line` and `PipeRequest` so the UI thread can share a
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
        Self::start_default_with_token(port, wakeup_hwnd, wakeup_msg, None)
    }

    pub fn start_default_with_token(
        port: u16,
        wakeup_hwnd: isize,
        wakeup_msg: u32,
        auth_token: Option<String>,
    ) -> Result<(Self, mpsc::Receiver<PipeRequest>), PlatformError> {
        let addr = format!("127.0.0.1:{port}");
        Self::start_with_options(&addr, wakeup_hwnd, wakeup_msg, auth_token, false)
    }

    pub fn start(
        bind_addr: &str,
        wakeup_hwnd: isize,
        wakeup_msg: u32,
    ) -> Result<(Self, mpsc::Receiver<PipeRequest>), PlatformError> {
        Self::start_with_options(bind_addr, wakeup_hwnd, wakeup_msg, None, false)
    }

    pub fn start_with_options(
        bind_addr: &str,
        wakeup_hwnd: isize,
        wakeup_msg: u32,
        auth_token: Option<String>,
        allow_non_loopback: bool,
    ) -> Result<(Self, mpsc::Receiver<PipeRequest>), PlatformError> {
        let resolved = resolve_bind_addr(bind_addr, allow_non_loopback)?;
        let socket = UdpSocket::bind(resolved)
            .map_err(|e| PlatformError::InvalidArgument(format!("udp bind {bind_addr}: {e}")))?;
        let local_addr = socket
            .local_addr()
            .map_err(|e| PlatformError::InvalidArgument(format!("udp local_addr: {e}")))?;

        if !allow_non_loopback && !local_addr.ip().is_loopback() {
            return Err(PlatformError::InvalidArgument(format!(
                "udp bind address must be loopback: {local_addr}"
            )));
        }

        let normalized_token = auth_token.and_then(|t| {
            let trimmed = t.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        });

        let (tx, rx) = mpsc::channel::<PipeRequest>();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);

        let join = thread::Builder::new()
            .name("tt-udp-server".to_string())
            .spawn(move || {
                run_udp_loop(
                    socket,
                    wakeup_hwnd,
                    wakeup_msg,
                    normalized_token,
                    stop_bg,
                    tx,
                );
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
        // Wake recv_from immediately with a 1-byte datagram.
        let target = wakeup_target_addr(self.local_addr);
        let wake_bind = wakeup_bind_addr(target);
        if let Ok(wake) = UdpSocket::bind(wake_bind) {
            let _ = wake.send_to(&[0u8], target);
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

/// Maps a bound UDP socket address to a valid local wakeup target address.
///
/// On Windows, sending a datagram to an unspecified address (`0.0.0.0` or `::`)
/// fails with `WSAEADDRNOTAVAIL`, so unspecified addresses are mapped to the
/// corresponding loopback address (`127.0.0.1` or `::1`) while preserving the port.
pub fn wakeup_target_addr(local_addr: SocketAddr) -> SocketAddr {
    match local_addr {
        SocketAddr::V4(v4) if v4.ip().is_unspecified() => {
            SocketAddr::from((Ipv4Addr::LOCALHOST, v4.port()))
        }
        SocketAddr::V6(v6) if v6.ip().is_unspecified() => {
            SocketAddr::from((Ipv6Addr::LOCALHOST, v6.port()))
        }
        other => other,
    }
}

fn wakeup_bind_addr(target: SocketAddr) -> &'static str {
    match target {
        SocketAddr::V6(_) if target.ip().is_loopback() => "[::1]:0",
        SocketAddr::V6(_) => "[::]:0",
        SocketAddr::V4(_) if target.ip().is_loopback() => "127.0.0.1:0",
        SocketAddr::V4(_) => "0.0.0.0:0",
    }
}

fn resolve_bind_addr(
    bind_addr: &str,
    allow_non_loopback: bool,
) -> Result<SocketAddr, PlatformError> {
    let mut addrs = bind_addr.to_socket_addrs().map_err(|e| {
        PlatformError::InvalidArgument(format!("invalid udp bind {bind_addr}: {e}"))
    })?;
    let addr = addrs.next().ok_or_else(|| {
        PlatformError::InvalidArgument(format!("udp bind resolved to no addresses: {bind_addr}"))
    })?;
    if !allow_non_loopback && !addr.ip().is_loopback() {
        return Err(PlatformError::InvalidArgument(format!(
            "udp bind address must be loopback: {bind_addr}"
        )));
    }
    Ok(addr)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff = 0u8;
    for i in 0..max_len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= x ^ y;
    }
    diff == 0 && a.len() == b.len()
}

/// Validates the optional UDP authentication token and strips the token prefix
/// when using the text `token=<secret> <command>` format.
///
/// Supported authenticated formats:
/// - Text: `token=<secret> <command>` (whitespace-separated)
/// - JSON: `{"token":"<secret>", ...}`
fn authenticate_datagram(raw: &str, expected_token: Option<&str>) -> Option<String> {
    let Some(expected) = expected_token else {
        return Some(raw.to_string());
    };

    if raw.starts_with('{') {
        let val: Value = serde_json::from_str(raw).ok()?;
        let provided = val.get("token").and_then(Value::as_str)?;
        if provided.len() > MAX_TOKEN_BYTES {
            return None;
        }
        if constant_time_eq(provided.as_bytes(), expected.as_bytes()) {
            return Some(raw.to_string());
        }
        return None;
    }

    let prefix = b"token=";
    let head = raw.as_bytes().get(..prefix.len())?;
    if !head.eq_ignore_ascii_case(prefix) {
        return None;
    }
    let after_prefix = &raw[prefix.len()..];
    let split_idx = after_prefix.find(char::is_whitespace)?;
    let provided = &after_prefix[..split_idx];
    if provided.is_empty() || provided.len() > MAX_TOKEN_BYTES {
        return None;
    }
    if !constant_time_eq(provided.as_bytes(), expected.as_bytes()) {
        return None;
    }
    let command = after_prefix[split_idx..].trim();
    if command.is_empty() {
        return None;
    }
    Some(command.to_string())
}

fn run_udp_loop(
    socket: UdpSocket,
    wakeup_hwnd: isize,
    wakeup_msg: u32,
    auth_token: Option<String>,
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

        let Some(command_line) = authenticate_datagram(&raw, auth_token.as_deref()) else {
            let _ = socket.send_to(br#"{"error":"unauthorized"}"#, peer);
            continue;
        };

        let Some(reply_text) = dispatch_ipc_line(command_line, wakeup_hwnd, wakeup_msg, &tx) else {
            break;
        };

        let _ = socket.send_to(reply_text.as_bytes(), peer);
    }
}
