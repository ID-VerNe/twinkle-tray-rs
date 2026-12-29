use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::Value;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, HWND,
    LPARAM, WPARAM,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::cli::{parse_args, CliArgs};
use crate::PlatformError;

/// Default named pipe path matching original Twinkle Tray IPC (`src/Utils.js`).
pub const DEFAULT_PIPE_NAME: &str = r"\\.\pipe\twinkle-tray\cmds";

const PIPE_BUFFER_SIZE: u32 = 4096;
const MAX_REQUEST_BYTES: usize = 16 * 1024;
const REPLY_TIMEOUT: Duration = Duration::from_secs(2);

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

/// A parsed command received from the named pipe server.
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

/// Parses a single UTF-8 line sent to the named pipe server.
///
/// Accepts:
/// 1. Original Twinkle Tray JSON envelopes like `{"type":"list","data":false}`.
/// 2. JSON-serialized `CliArgs`.
/// 3. Raw CLI flags like `--Set=50 --All` or `--List`.
pub fn parse_pipe_line(line: &str) -> Option<CliArgs> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.starts_with('{') {
        if let Ok(cli) = serde_json::from_str::<CliArgs>(trimmed) {
            if cli.is_action_command()
                || cli.monitor_num.is_some()
                || cli.monitor_id.is_some()
                || cli.all
            {
                return Some(cli);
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
                    _ => return None,
                }
                return Some(cli);
            }
        }
        return None;
    }

    let tokens = split_command_line(trimmed);
    if tokens.is_empty() {
        return None;
    }
    Some(parse_args(tokens))
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Lightweight blocking Windows named pipe server running on a dedicated `std::thread`.
pub struct NamedPipeServer {
    pipe_name: String,
    stop: Arc<AtomicBool>,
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
        let (tx, rx) = mpsc::channel::<PipeRequest>();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let name_bg = pipe_name.to_string();

        let join = thread::Builder::new()
            .name("tt-pipe-server".to_string())
            .spawn(move || {
                run_server_loop(&name_bg, wakeup_hwnd, wakeup_msg, stop_bg, tx);
            })
            .map_err(|e| PlatformError::InvalidArgument(format!("spawn pipe thread: {e}")))?;

        Ok((
            Self {
                pipe_name: pipe_name.to_string(),
                stop,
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
        // Unblock ConnectNamedPipe by briefly connecting a dummy client.
        let wide = to_wide_null(&self.pipe_name);
        unsafe {
            if let Ok(h) = CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            ) {
                let _ = CloseHandle(h);
            }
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

fn run_server_loop(
    pipe_name: &str,
    wakeup_hwnd: isize,
    wakeup_msg: u32,
    stop: Arc<AtomicBool>,
    tx: mpsc::Sender<PipeRequest>,
) {
    let wide = to_wide_null(pipe_name);

    while !stop.load(Ordering::SeqCst) {
        let pipe = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                PIPE_BUFFER_SIZE,
                PIPE_BUFFER_SIZE,
                0,
                None,
            )
        };
        if pipe.is_invalid() {
            thread::sleep(Duration::from_millis(200));
            continue;
        }
        let guard = HandleGuard(pipe);

        let connected = unsafe { ConnectNamedPipe(guard.0, None) };
        let is_connected = connected.is_ok() || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
        if !is_connected || stop.load(Ordering::SeqCst) {
            unsafe {
                let _ = DisconnectNamedPipe(guard.0);
            }
            continue;
        }

        let raw = read_line(guard.0);
        if raw.trim().is_empty() {
            unsafe {
                let _ = DisconnectNamedPipe(guard.0);
            }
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

        write_line(guard.0, &reply_text);
        unsafe {
            let _ = FlushFileBuffers(guard.0);
            let _ = DisconnectNamedPipe(guard.0);
        }
    }
}

fn read_line(handle: HANDLE) -> String {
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

fn write_line(handle: HANDLE, text: &str) {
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
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .map_err(|e| PlatformError::win32("CreateFileW(pipe)", e.code().0 as u32))?;
    let guard = HandleGuard(handle);

    write_line(guard.0, line);
    Ok(read_line(guard.0))
}
