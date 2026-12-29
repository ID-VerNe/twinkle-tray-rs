use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, REG_VALUE_TYPE,
};

use crate::PlatformError;

pub const RUN_KEY_PATH: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
pub const APP_VALUE_NAME: &str = "Twinkle Tray RS";

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

/// Formats an executable path and optional arguments for a Windows `Run` registry value.
pub fn build_launch_command(exe_path: &Path, args: &[&str]) -> String {
    let mut cmd = format!("\"{}\"", exe_path.display());
    for arg in args {
        if arg.is_empty() {
            continue;
        }
        cmd.push(' ');
        if arg.contains(' ') && !arg.starts_with('"') {
            cmd.push('"');
            cmd.push_str(arg);
            cmd.push('"');
        } else {
            cmd.push_str(arg);
        }
    }
    cmd
}

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

fn open_run_key(write: bool) -> Result<RegKeyGuard, PlatformError> {
    let path_wide = to_wide_null(RUN_KEY_PATH);
    let access = if write { KEY_WRITE } else { KEY_READ };
    let mut key = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(path_wide.as_ptr()),
            0,
            access,
            &mut key,
        )
    };
    if status != WIN32_ERROR(0) {
        return Err(PlatformError::win32("RegOpenKeyExW", status.0));
    }
    Ok(RegKeyGuard(key))
}

pub fn read_autolaunch_command(value_name: &str) -> Result<Option<String>, PlatformError> {
    let key = open_run_key(false)?;
    let name_wide = to_wide_null(value_name);
    let mut kind = REG_VALUE_TYPE::default();
    let mut size: u32 = 0;

    let status = unsafe {
        RegQueryValueExW(
            key.0,
            PCWSTR(name_wide.as_ptr()),
            None,
            Some(&mut kind),
            None,
            Some(&mut size),
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if status != WIN32_ERROR(0) {
        return Err(PlatformError::win32("RegQueryValueExW(size)", status.0));
    }

    let mut buf = vec![0u8; size as usize];
    let status = unsafe {
        RegQueryValueExW(
            key.0,
            PCWSTR(name_wide.as_ptr()),
            None,
            Some(&mut kind),
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        )
    };
    if status != WIN32_ERROR(0) {
        return Err(PlatformError::win32("RegQueryValueExW(data)", status.0));
    }

    let u16s: Vec<u16> = buf
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect();
    let trimmed = u16s.split(|&c| c == 0).next().unwrap_or(&[]);
    Ok(Some(String::from_utf16_lossy(trimmed)))
}

pub fn is_autolaunch_enabled(value_name: &str) -> Result<bool, PlatformError> {
    Ok(read_autolaunch_command(value_name)?.is_some())
}

pub fn set_autolaunch(
    value_name: &str,
    exe_path: &Path,
    args: &[&str],
) -> Result<(), PlatformError> {
    let key = open_run_key(true)?;
    let name_wide = to_wide_null(value_name);
    let cmd = build_launch_command(exe_path, args);
    let cmd_wide = to_wide_null(&cmd);
    let bytes: &[u8] =
        unsafe { std::slice::from_raw_parts(cmd_wide.as_ptr() as *const u8, cmd_wide.len() * 2) };

    let status =
        unsafe { RegSetValueExW(key.0, PCWSTR(name_wide.as_ptr()), 0, REG_SZ, Some(bytes)) };
    if status != WIN32_ERROR(0) {
        return Err(PlatformError::win32("RegSetValueExW", status.0));
    }
    Ok(())
}

pub fn remove_autolaunch(value_name: &str) -> Result<(), PlatformError> {
    let key = open_run_key(true)?;
    let name_wide = to_wide_null(value_name);
    let status = unsafe { RegDeleteValueW(key.0, PCWSTR(name_wide.as_ptr())) };
    if status == ERROR_FILE_NOT_FOUND || status == WIN32_ERROR(0) {
        return Ok(());
    }
    Err(PlatformError::win32("RegDeleteValueW", status.0))
}

pub fn is_enabled() -> Result<bool, PlatformError> {
    is_autolaunch_enabled(APP_VALUE_NAME)
}

pub fn enable_current_exe() -> Result<(), PlatformError> {
    let exe = std::env::current_exe()
        .map_err(|e| PlatformError::InvalidArgument(format!("current_exe failed: {e}")))?;
    set_autolaunch(APP_VALUE_NAME, &exe, &[])
}

pub fn disable() -> Result<(), PlatformError> {
    remove_autolaunch(APP_VALUE_NAME)
}
