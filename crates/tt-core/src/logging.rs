//! Lightweight rotating file logger with zero external dependencies.

use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::storage::StoragePaths;

/// Maximum log file size before rotation (2 MiB).
pub const DEFAULT_MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

/// Thread-safe rotating file logger writing timestamped lines with 1 backup file (`<file>.1`).
#[derive(Debug)]
pub struct RotatingLogger {
    path: PathBuf,
    max_bytes: u64,
    lock: Mutex<()>,
}

impl RotatingLogger {
    /// Creates a new logger targeting `path` with the default 2 MiB rotation threshold.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self::with_max_bytes(path, DEFAULT_MAX_LOG_BYTES)
    }

    /// Creates a new logger targeting `path` with a custom rotation threshold in bytes.
    pub fn with_max_bytes(path: impl Into<PathBuf>, max_bytes: u64) -> Self {
        Self {
            path: path.into(),
            max_bytes: max_bytes.max(1),
            lock: Mutex::new(()),
        }
    }

    /// Returns the primary log file path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the single backup file path (`<log_file>.1`).
    pub fn backup_path(&self) -> PathBuf {
        let mut os = self.path.as_os_str().to_os_string();
        os.push(".1");
        PathBuf::from(os)
    }

    /// Appends a formatted timestamped entry to the log file, rotating when needed.
    pub fn log(&self, level: &str, component: &str, message: &str) -> io::Result<()> {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        let clean_msg = message.trim_end_matches(['\r', '\n']);
        let line = format!(
            "[{}] [{}] [{}] {}\n",
            format_utc_timestamp(SystemTime::now()),
            level,
            component,
            clean_msg
        );

        if let Ok(meta) = fs::metadata(&self.path) {
            if meta.len().saturating_add(line.len() as u64) > self.max_bytes {
                self.rotate_locked()?;
            }
        }

        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(line.as_bytes())?;
        file.flush()
    }

    pub fn info(&self, component: &str, message: &str) {
        let _ = self.log("INFO", component, message);
    }

    pub fn warn(&self, component: &str, message: &str) {
        let _ = self.log("WARN", component, message);
    }

    pub fn error(&self, component: &str, message: &str) {
        let _ = self.log("ERROR", component, message);
    }

    /// Reads up to `max_lines` most recent lines from the current log file.
    pub fn read_recent_lines(&self, max_lines: usize) -> Vec<String> {
        if max_lines == 0 {
            return Vec::new();
        }
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let Ok(file) = fs::File::open(&self.path) else {
            return Vec::new();
        };
        let reader = BufReader::new(file);
        let mut ring = VecDeque::with_capacity(max_lines.min(256));
        for line in reader.lines().map_while(Result::ok) {
            if ring.len() == max_lines {
                ring.pop_front();
            }
            ring.push_back(line);
        }
        ring.into_iter().collect()
    }

    fn rotate_locked(&self) -> io::Result<()> {
        let backup = self.backup_path();
        let _ = fs::remove_file(&backup);
        if self.path.exists() {
            fs::rename(&self.path, &backup)?;
        }
        Ok(())
    }
}

/// Returns the process-wide default logger pointing at `StoragePaths::default_paths().log_file()`.
pub fn default_logger() -> &'static RotatingLogger {
    static LOGGER: OnceLock<RotatingLogger> = OnceLock::new();
    LOGGER.get_or_init(|| RotatingLogger::new(StoragePaths::default_paths().log_file()))
}

/// Formats `time` as `YYYY-MM-DD HH:MM:SS.mmmZ` without external date/time crates.
pub fn format_utc_timestamp(time: SystemTime) -> String {
    let dur = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let total_secs = dur.as_secs();
    let millis = dur.subsec_millis();
    let days = (total_secs / 86_400) as i64;
    let secs_of_day = total_secs % 86_400;
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Formats `time` as a Windows- and POSIX-safe UTC filename stamp (`YYYYMMDD-HHMMSS`).
pub(crate) fn format_utc_filename_timestamp(time: SystemTime) -> String {
    let dur = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let total_secs = dur.as_secs();
    let days = (total_secs / 86_400) as i64;
    let secs_of_day = total_secs % 86_400;
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

/// Howard Hinnant's civil-from-days algorithm converting days since 1970-01-01 to `(Y, M, D)`.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}
