use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::slice;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_COPYDATA,
};

use crate::cli::{deserialize_command, serialize_command, CliArgs};
use crate::PlatformError;

pub const DEFAULT_MUTEX_NAME: &str = "Local\\TwinkleTrayRs.SingleInstance";
/// Magic identifier placed in `COPYDATASTRUCT::dwData` for CLI forwarding.
pub const COPYDATA_CLI_MAGIC: usize = 0x5454_434C; // "TTCL"

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

/// Named Win32 mutex guard ensuring only one primary instance runs per session.
pub struct SingleInstanceGuard {
    handle: HANDLE,
    is_primary: bool,
}

impl SingleInstanceGuard {
    pub fn try_acquire_default() -> Result<Self, PlatformError> {
        Self::acquire(DEFAULT_MUTEX_NAME)
    }

    pub fn acquire(name: &str) -> Result<Self, PlatformError> {
        let wide = to_wide_null(name);
        let handle = unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) }
            .map_err(|e| PlatformError::win32("CreateMutexW", e.code().0 as u32))?;
        let last_err = unsafe { GetLastError() };
        let is_primary = last_err != ERROR_ALREADY_EXISTS;
        Ok(Self { handle, is_primary })
    }

    pub fn is_primary(&self) -> bool {
        self.is_primary
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

/// Sends a UTF-8 JSON CLI payload to `hwnd` using `WM_COPYDATA`.
pub fn send_copydata_command(hwnd: isize, cmd_json: &str) -> Result<bool, PlatformError> {
    let bytes = cmd_json.as_bytes();
    let cds = COPYDATASTRUCT {
        dwData: COPYDATA_CLI_MAGIC,
        cbData: u32::try_from(bytes.len())
            .map_err(|_| PlatformError::InvalidArgument("command payload too large".into()))?,
        lpData: bytes.as_ptr() as *mut _,
    };

    let mut result: usize = 0;
    let lres = unsafe {
        SendMessageTimeoutW(
            HWND(hwnd as *mut _),
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&cds as *const COPYDATASTRUCT as isize),
            SMTO_ABORTIFHUNG,
            1500,
            Some(&mut result),
        )
    };
    Ok(lres.0 != 0)
}

/// Finds a running instance window by Win32 class name and forwards `cmd`.
/// Returns `Ok(false)` if no matching window exists.
pub fn find_window_and_forward(class_name: &str, cmd: &CliArgs) -> Result<bool, PlatformError> {
    let wide = to_wide_null(class_name);
    let hwnd = unsafe { FindWindowW(PCWSTR(wide.as_ptr()), PCWSTR::null()) }
        .unwrap_or_default();
    if hwnd.0.is_null() {
        return Ok(false);
    }
    let json = serialize_command(cmd)?;
    send_copydata_command(hwnd.0 as isize, &json)
}

/// Decodes a `WM_COPYDATA` payload received in a window procedure.
///
/// # Safety
/// Caller must ensure `ptr` is valid for reading `len` bytes when non-null.
pub unsafe fn decode_copydata(dw_data: usize, ptr: *const u8, len: usize) -> Option<CliArgs> {
    if dw_data != COPYDATA_CLI_MAGIC || ptr.is_null() || len == 0 {
        return None;
    }
    let bytes = slice::from_raw_parts(ptr, len);
    let text = std::str::from_utf8(bytes).ok()?;
    deserialize_command(text).ok()
}
