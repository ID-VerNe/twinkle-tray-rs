use std::ffi::c_void;
use std::mem::size_of;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::Value;
use tt_core::to_wide_null;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, BOOL, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED,
    GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL, HWND, LPARAM, WAIT_EVENT, WAIT_OBJECT_0,
    WAIT_TIMEOUT, WPARAM,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
    FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, OpenProcessToken, ResetEvent, SetEvent,
    WaitForMultipleObjects, INFINITE,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::cli::{parse_args_strict, CliArgs};
use crate::PlatformError;

/// Default named pipe path matching original Twinkle Tray IPC (`src/Utils.js`).
pub const DEFAULT_PIPE_NAME: &str = r"\\.\pipe\twinkle-tray\cmds";

const PIPE_BUFFER_SIZE: u32 = 4096;
const MAX_REQUEST_BYTES: usize = 16 * 1024;
const REPLY_TIMEOUT: Duration = Duration::from_secs(2);
const IO_TIMEOUT: Duration = Duration::from_secs(2);

/// A parsed command received from the named pipe or UDP server.
pub struct PipeRequest {
    pub args: CliArgs,
    pub raw: String,
    pub reply: mpsc::SyncSender<String>,
}

/// Tokenizes a command-line string into arguments while preserving double-quoted segments.
pub fn split_command_line(line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;

    for ch in line.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    args.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
}

/// Parses a single UTF-8 line sent to the named pipe server, returning a detailed
/// error message if the command syntax is invalid.
pub fn parse_pipe_line_strict(line: &str) -> Result<CliArgs, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err("invalid command".to_string());
    }

    if trimmed.starts_with('{') {
        if let Ok(cli) = serde_json::from_str::<CliArgs>(trimmed) {
            if cli.is_action_command() || cli.has_monitor_target() || cli.show_on_start {
                return Ok(cli);
            }
        }
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            if let Some(cmd_type) = val.get("type").and_then(Value::as_str) {
                let mut cli = CliArgs::default();
                match cmd_type.to_ascii_lowercase().as_str() {
                    "list" => cli.list = true,
                    "overlay" => cli.overlay = true,
                    "panel" => cli.panel = true,
                    "settings" => cli.settings = true,
                    "usetime" => cli.use_time = true,
                    "turnoffdisplays" => cli.turn_off_displays = true,
                    _ => return Err("invalid command".to_string()),
                }
                return Ok(cli);
            }
        }
        return Err("invalid command".to_string());
    }

    let tokens = split_command_line(trimmed);
    if tokens.is_empty() {
        return Err("invalid command".to_string());
    }
    parse_args_strict(tokens)
}

/// Parses a single UTF-8 line sent to the named pipe server.
///
/// Accepts:
/// 1. Original Twinkle Tray JSON envelopes like `{"type":"list","data":false}`.
/// 2. JSON-serialized `CliArgs`.
/// 3. Raw CLI flags like `--Set=50 --All` or `--List`.
pub fn parse_pipe_line(line: &str) -> Option<CliArgs> {
    parse_pipe_line_strict(line).ok()
}

/// Shared IPC dispatch helper used by both the named pipe and UDP server loops.
///
/// Guards `parse_pipe_line_strict` against panics, validates action commands,
/// forwards valid commands to the UI channel, wakes the UI window if
/// `wakeup_hwnd != 0`, and waits up to `REPLY_TIMEOUT` for a response.
/// Returns `None` if the receiver has been dropped so callers can exit their
/// accept loop cleanly.
pub(crate) fn dispatch_ipc_line(
    raw: String,
    wakeup_hwnd: isize,
    wakeup_msg: u32,
    tx: &mpsc::Sender<PipeRequest>,
) -> Option<String> {
    let parsed = match catch_unwind(AssertUnwindSafe(|| parse_pipe_line_strict(&raw))) {
        Ok(res) => res,
        Err(_) => Err("invalid command".to_string()),
    };

    let args = match parsed {
        Ok(args) => args,
        Err(msg) => return Some(serde_json::json!({ "error": msg }).to_string()),
    };

    if args.is_action_command() || args.has_monitor_target() {
        if let Err(msg) = args.validate_command() {
            return Some(serde_json::json!({ "error": msg }).to_string());
        }
    }

    let (reply_tx, reply_rx) = mpsc::sync_channel::<String>(1);
    if tx
        .send(PipeRequest {
            args,
            raw,
            reply: reply_tx,
        })
        .is_err()
    {
        return None;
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

    let reply_text = reply_rx
        .recv_timeout(REPLY_TIMEOUT)
        .unwrap_or_else(|_| r#"{"error":"timeout"}"#.to_string());
    Some(reply_text)
}

struct HandleGuard(HANDLE);

// Win32 named pipe and event handles can safely be transferred/signaled across threads.
unsafe impl Send for HandleGuard {}
unsafe impl Sync for HandleGuard {}

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0 .0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct LocalMemGuard(*mut c_void);

impl Drop for LocalMemGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = LocalFree(HLOCAL(self.0));
            }
        }
    }
}

/// Builds a Win32 `SECURITY_DESCRIPTOR` with an explicit DACL granting
/// `GENERIC_ALL` exclusively to the current process token's user SID.
fn create_current_user_security_descriptor() -> Result<LocalMemGuard, PlatformError> {
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
        .map_err(|e| PlatformError::win32("OpenProcessToken", e.code().0 as u32))?;
    let token_guard = HandleGuard(token);

    let mut needed = 0u32;
    let _ = unsafe { GetTokenInformation(token_guard.0, TokenUser, None, 0, &mut needed) };
    if needed == 0 {
        return Err(PlatformError::win32("GetTokenInformation(size)", unsafe {
            GetLastError().0
        }));
    }

    let mut buf = vec![0u8; needed as usize];
    unsafe {
        GetTokenInformation(
            token_guard.0,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
    }
    .map_err(|e| PlatformError::win32("GetTokenInformation(TokenUser)", e.code().0 as u32))?;

    let token_user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
    let mut sid_pwstr = PWSTR::null();
    unsafe { ConvertSidToStringSidW(token_user.User.Sid, &mut sid_pwstr) }
        .map_err(|e| PlatformError::win32("ConvertSidToStringSidW", e.code().0 as u32))?;
    let _sid_mem = LocalMemGuard(sid_pwstr.0.cast());

    let sid_str = unsafe { sid_pwstr.to_string() }
        .map_err(|e| PlatformError::InvalidArgument(format!("decode user SID: {e}")))?;

    let sddl = format!("D:(A;;GA;;;{sid_str})");
    let sddl_wide = to_wide_null(&sddl);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl_wide.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .map_err(|e| {
        PlatformError::win32(
            "ConvertStringSecurityDescriptorToSecurityDescriptorW",
            e.code().0 as u32,
        )
    })?;

    Ok(LocalMemGuard(sd.0))
}

fn create_hardened_pipe(pipe_name: &str) -> Result<HandleGuard, PlatformError> {
    let sd = create_current_user_security_descriptor()?;
    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: BOOL(0),
    };
    let wide = to_wide_null(pipe_name);
    let pipe = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            PIPE_BUFFER_SIZE,
            PIPE_BUFFER_SIZE,
            0,
            Some(&sa),
        )
    };
    if pipe.is_invalid() {
        return Err(PlatformError::win32("CreateNamedPipeW", unsafe {
            GetLastError().0
        }));
    }
    Ok(HandleGuard(pipe))
}

fn create_manual_reset_event() -> Result<HandleGuard, PlatformError> {
    let event = unsafe { CreateEventW(None, true, false, None) }
        .map_err(|e| PlatformError::win32("CreateEventW", e.code().0 as u32))?;
    Ok(HandleGuard(event))
}

/// Hardened overlapped Windows named pipe server running on a dedicated `std::thread`.
pub struct NamedPipeServer {
    pipe_name: String,
    stop: Arc<AtomicBool>,
    stop_event: Arc<HandleGuard>,
    handle: Option<JoinHandle<()>>,
}

impl NamedPipeServer {
    pub fn start_default(
        wakeup_hwnd: isize,
        wakeup_msg: u32,
    ) -> Result<(Self, mpsc::Receiver<PipeRequest>), PlatformError> {
        Self::start(DEFAULT_PIPE_NAME, wakeup_hwnd, wakeup_msg)
    }

    pub fn start(
        pipe_name: &str,
        wakeup_hwnd: isize,
        wakeup_msg: u32,
    ) -> Result<(Self, mpsc::Receiver<PipeRequest>), PlatformError> {
        let pipe = create_hardened_pipe(pipe_name)?;
        let stop_event = Arc::new(create_manual_reset_event()?);
        let (tx, rx) = mpsc::channel::<PipeRequest>();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let stop_event_bg = Arc::clone(&stop_event);

        let join = thread::Builder::new()
            .name("tt-pipe-server".to_string())
            .spawn(move || {
                run_server_loop(pipe, wakeup_hwnd, wakeup_msg, stop_bg, stop_event_bg, tx);
            })
            .map_err(|e| PlatformError::InvalidArgument(format!("spawn pipe thread: {e}")))?;

        Ok((
            Self {
                pipe_name: pipe_name.to_string(),
                stop,
                stop_event,
                handle: Some(join),
            },
            rx,
        ))
    }

    pub fn pipe_name(&self) -> &str {
        &self.pipe_name
    }

    /// Signals the background thread to exit and waits for it to join cleanly.
    pub fn shutdown(&mut self) {
        if self.stop.swap(true, Ordering::SeqCst) {
            return;
        }
        unsafe {
            let _ = SetEvent(self.stop_event.0);
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for NamedPipeServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

enum OverlappedWait {
    Completed(u32),
    Stopped,
    TimedOut,
    Failed,
}

fn wait_overlapped(
    pipe: HANDLE,
    overlapped: &mut OVERLAPPED,
    stop_event: HANDLE,
    io_event: HANDLE,
    timeout_ms: u32,
) -> OverlappedWait {
    let handles = [stop_event, io_event];
    let wait = unsafe { WaitForMultipleObjects(&handles, false, timeout_ms) };
    let io_signaled = WAIT_EVENT(WAIT_OBJECT_0.0 + 1);

    if wait == io_signaled {
        let mut transferred = 0u32;
        return match unsafe { GetOverlappedResult(pipe, overlapped, &mut transferred, false) } {
            Ok(()) => OverlappedWait::Completed(transferred),
            Err(_) => OverlappedWait::Failed,
        };
    }

    // Cancel pending I/O and block until the kernel releases the stack OVERLAPPED & buffer.
    unsafe {
        let _ = CancelIoEx(pipe, Some(overlapped));
        let mut transferred = 0u32;
        let _ = GetOverlappedResult(pipe, overlapped, &mut transferred, true);
    }

    if wait == WAIT_OBJECT_0 {
        OverlappedWait::Stopped
    } else if wait == WAIT_TIMEOUT {
        OverlappedWait::TimedOut
    } else {
        OverlappedWait::Failed
    }
}

enum ConnectStatus {
    Connected,
    Stopped,
    Failed,
}

fn connect_overlapped(pipe: HANDLE, stop_event: HANDLE, io_event: HANDLE) -> ConnectStatus {
    unsafe {
        let _ = ResetEvent(io_event);
    }
    let mut overlapped = OVERLAPPED {
        hEvent: io_event,
        ..Default::default()
    };

    match unsafe { ConnectNamedPipe(pipe, Some(&mut overlapped)) } {
        Ok(()) => ConnectStatus::Connected,
        Err(_) => match unsafe { GetLastError() } {
            ERROR_PIPE_CONNECTED => ConnectStatus::Connected,
            ERROR_IO_PENDING => {
                match wait_overlapped(pipe, &mut overlapped, stop_event, io_event, INFINITE) {
                    OverlappedWait::Completed(_) => ConnectStatus::Connected,
                    OverlappedWait::Stopped => ConnectStatus::Stopped,
                    OverlappedWait::TimedOut | OverlappedWait::Failed => ConnectStatus::Failed,
                }
            }
            _ => ConnectStatus::Failed,
        },
    }
}

fn remaining_timeout_ms(deadline: Instant) -> Option<u32> {
    let rem = deadline.saturating_duration_since(Instant::now());
    if rem.is_zero() {
        return None;
    }
    Some(rem.as_millis().clamp(1, u32::MAX as u128) as u32)
}

fn read_line_overlapped(
    pipe: HANDLE,
    stop_event: HANDLE,
    io_event: HANDLE,
    timeout: Duration,
) -> Option<String> {
    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    let mut chunk = [0u8; 512];

    while out.len() < MAX_REQUEST_BYTES {
        let timeout_ms = remaining_timeout_ms(deadline)?;
        unsafe {
            let _ = ResetEvent(io_event);
        }
        let mut overlapped = OVERLAPPED {
            hEvent: io_event,
            ..Default::default()
        };
        let mut read = 0u32;

        let ok = unsafe {
            ReadFile(
                pipe,
                Some(&mut chunk),
                Some(&mut read),
                Some(&mut overlapped),
            )
        };
        let bytes_read = match ok {
            Ok(()) => read,
            Err(_) => {
                if unsafe { GetLastError() } == ERROR_IO_PENDING {
                    match wait_overlapped(pipe, &mut overlapped, stop_event, io_event, timeout_ms) {
                        OverlappedWait::Completed(n) => n,
                        OverlappedWait::Stopped | OverlappedWait::TimedOut => return None,
                        OverlappedWait::Failed => break,
                    }
                } else {
                    // Includes ERROR_BROKEN_PIPE (EOF) and other client disconnects.
                    break;
                }
            }
        };

        if bytes_read == 0 {
            break;
        }
        let slice = &chunk[..bytes_read as usize];
        if let Some(pos) = slice.iter().position(|&b| b == b'\n') {
            out.extend_from_slice(&slice[..pos]);
            break;
        }
        out.extend_from_slice(slice);
        if (bytes_read as usize) < chunk.len() {
            break;
        }
    }

    Some(String::from_utf8_lossy(&out).trim().to_string())
}

fn write_line_overlapped(
    pipe: HANDLE,
    text: &str,
    stop_event: HANDLE,
    io_event: HANDLE,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    let mut bytes = text.as_bytes().to_vec();
    if !bytes.ends_with(b"\n") {
        bytes.push(b'\n');
    }

    let mut offset = 0usize;
    while offset < bytes.len() {
        let Some(timeout_ms) = remaining_timeout_ms(deadline) else {
            return false;
        };
        unsafe {
            let _ = ResetEvent(io_event);
        }
        let mut overlapped = OVERLAPPED {
            hEvent: io_event,
            ..Default::default()
        };
        let mut written = 0u32;

        let ok = unsafe {
            WriteFile(
                pipe,
                Some(&bytes[offset..]),
                Some(&mut written),
                Some(&mut overlapped),
            )
        };
        let bytes_written = match ok {
            Ok(()) => written,
            Err(_) => {
                if unsafe { GetLastError() } == ERROR_IO_PENDING {
                    match wait_overlapped(pipe, &mut overlapped, stop_event, io_event, timeout_ms) {
                        OverlappedWait::Completed(n) => n,
                        OverlappedWait::Stopped
                        | OverlappedWait::TimedOut
                        | OverlappedWait::Failed => return false,
                    }
                } else {
                    return false;
                }
            }
        };

        if bytes_written == 0 {
            return false;
        }
        offset += bytes_written as usize;
    }

    true
}

fn run_server_loop(
    pipe: HandleGuard,
    wakeup_hwnd: isize,
    wakeup_msg: u32,
    stop: Arc<AtomicBool>,
    stop_event: Arc<HandleGuard>,
    tx: mpsc::Sender<PipeRequest>,
) {
    let Ok(io_event) = create_manual_reset_event() else {
        return;
    };

    while !stop.load(Ordering::SeqCst) {
        match connect_overlapped(pipe.0, stop_event.0, io_event.0) {
            ConnectStatus::Connected => {}
            ConnectStatus::Stopped => break,
            ConnectStatus::Failed => {
                unsafe {
                    let _ = DisconnectNamedPipe(pipe.0);
                }
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
                continue;
            }
        }

        if stop.load(Ordering::SeqCst) {
            unsafe {
                let _ = DisconnectNamedPipe(pipe.0);
            }
            break;
        }

        let Some(raw) = read_line_overlapped(pipe.0, stop_event.0, io_event.0, IO_TIMEOUT) else {
            unsafe {
                let _ = DisconnectNamedPipe(pipe.0);
            }
            continue;
        };
        if raw.trim().is_empty() {
            unsafe {
                let _ = DisconnectNamedPipe(pipe.0);
            }
            continue;
        }

        let Some(reply_text) = dispatch_ipc_line(raw, wakeup_hwnd, wakeup_msg, &tx) else {
            unsafe {
                let _ = DisconnectNamedPipe(pipe.0);
            }
            break;
        };

        let _ = write_line_overlapped(pipe.0, &reply_text, stop_event.0, io_event.0, IO_TIMEOUT);
        unsafe {
            let _ = DisconnectNamedPipe(pipe.0);
        }
    }
}

fn read_line_sync(handle: HANDLE) -> String {
    let mut out = Vec::new();
    let mut chunk = [0u8; 512];
    while out.len() < MAX_REQUEST_BYTES {
        let mut read = 0u32;
        let ok = unsafe { ReadFile(handle, Some(&mut chunk), Some(&mut read), None) };
        if ok.is_err() || read == 0 {
            break;
        }
        let slice = &chunk[..read as usize];
        if let Some(pos) = slice.iter().position(|&b| b == b'\n') {
            out.extend_from_slice(&slice[..pos]);
            break;
        }
        out.extend_from_slice(slice);
        if (read as usize) < chunk.len() {
            break;
        }
    }
    String::from_utf8_lossy(&out).trim().to_string()
}

fn write_line_sync(handle: HANDLE, text: &str) {
    let mut bytes = text.as_bytes().to_vec();
    if !bytes.ends_with(b"\n") {
        bytes.push(b'\n');
    }
    let mut written = 0u32;
    unsafe {
        let _ = WriteFile(handle, Some(&bytes), Some(&mut written), None);
    }
}

/// Sends a single command line to a running named pipe server and returns the response.
pub fn send_pipe_command(pipe_name: &str, line: &str) -> Result<String, PlatformError> {
    let wide = to_wide_null(pipe_name);
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            None,
        )
    }
    .map_err(|e| PlatformError::win32("CreateFileW(pipe)", e.code().0 as u32))?;
    let guard = HandleGuard(handle);

    write_line_sync(guard.0, line);
    Ok(read_line_sync(guard.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_ipc_line_returns_valid_reply() {
        let (tx, rx) = mpsc::channel::<PipeRequest>();
        let worker = thread::spawn(move || {
            let req = rx.recv().expect("receive request");
            assert!(req.args.list);
            assert_eq!(req.raw, "--List");
            req.reply.send(r#"[{"num":1}]"#.to_string()).unwrap();
        });

        let reply = dispatch_ipc_line("--List".to_string(), 0, 0, &tx);
        assert_eq!(reply.as_deref(), Some(r#"[{"num":1}]"#));
        worker.join().unwrap();
    }

    #[test]
    fn dispatch_ipc_line_rejects_invalid_command() {
        let (tx, rx) = mpsc::channel::<PipeRequest>();
        let reply = dispatch_ipc_line(r#"{"type":"unknown"}"#.to_string(), 0, 0, &tx);
        assert_eq!(reply.as_deref(), Some(r#"{"error":"invalid command"}"#));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn dispatch_ipc_line_returns_none_when_receiver_dropped() {
        let (tx, rx) = mpsc::channel::<PipeRequest>();
        drop(rx);
        let reply = dispatch_ipc_line("--List".to_string(), 0, 0, &tx);
        assert_eq!(reply, None);
    }

    #[test]
    fn dispatch_ipc_line_returns_timeout_when_reply_sender_dropped() {
        let (tx, rx) = mpsc::channel::<PipeRequest>();
        let worker = thread::spawn(move || {
            let req = rx.recv().expect("receive request");
            drop(req.reply);
        });

        let reply = dispatch_ipc_line("--List".to_string(), 0, 0, &tx);
        assert_eq!(reply.as_deref(), Some(r#"{"error":"timeout"}"#));
        worker.join().unwrap();
    }

    #[test]
    fn dispatch_ipc_line_rejects_unknown_flags_and_missing_targets() {
        let (tx, rx) = mpsc::channel::<PipeRequest>();

        let unknown = dispatch_ipc_line("--unknown".to_string(), 0, 0, &tx).unwrap();
        let val: serde_json::Value = serde_json::from_str(&unknown).unwrap();
        assert!(val.get("error").and_then(Value::as_str).is_some());
        assert!(rx.try_recv().is_err());

        let missing_target = dispatch_ipc_line("--Set=50".to_string(), 0, 0, &tx).unwrap();
        assert_eq!(missing_target, r#"{"error":"Missing monitor argument."}"#);
        assert!(rx.try_recv().is_err());

        let missing_action = dispatch_ipc_line("--All".to_string(), 0, 0, &tx).unwrap();
        assert_eq!(
            missing_action,
            r#"{"error":"Missing brightness argument."}"#
        );
        assert!(rx.try_recv().is_err());
    }
}
