use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Recorded state in the DDC/CI crash-isolation sentinel file (`ddc-unstable.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentinelState {
    pub active: bool,
    pub monitor_id: String,
    pub operation: String,
    pub timestamp_epoch_ms: u64,
}

/// Tracks risky DDC/CI driver calls on disk so crashes/hangs are detectable on next launch.
#[derive(Debug, Clone)]
pub struct DdcSentinel {
    path: PathBuf,
}

impl DdcSentinel {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Writes an active sentinel marker before invoking a DDC/CI driver call.
    pub fn begin(&self, monitor_id: &str, operation: &str) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let timestamp_epoch_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let state = SentinelState {
            active: true,
            monitor_id: monitor_id.to_string(),
            operation: operation.to_string(),
            timestamp_epoch_ms,
        };
        let json = serde_json::to_string(&state)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        fs::write(&self.path, json)
    }

    /// Removes the sentinel marker after a DDC/CI call completes normally.
    pub fn end(&self) -> io::Result<()> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }

    /// Clears any stale sentinel file.
    pub fn clear(&self) -> io::Result<()> {
        self.end()
    }

    /// Returns `Some(state)` if the previous run left an active sentinel behind.
    pub fn was_previous_run_unstable(&self) -> Option<SentinelState> {
        let raw = fs::read_to_string(&self.path).ok()?;
        let state: SentinelState = serde_json::from_str(&raw).ok()?;
        if state.active {
            Some(state)
        } else {
            None
        }
    }

    /// Begins a scoped guard that automatically clears the sentinel on drop.
    pub fn guard(&self, monitor_id: &str, operation: &str) -> io::Result<SentinelGuard<'_>> {
        self.begin(monitor_id, operation)?;
        Ok(SentinelGuard {
            sentinel: self,
            finished: false,
        })
    }
}

/// RAII guard that removes the DDC sentinel when dropped.
pub struct SentinelGuard<'a> {
    sentinel: &'a DdcSentinel,
    finished: bool,
}

impl SentinelGuard<'_> {
    pub fn finish(mut self) -> io::Result<()> {
        self.finished = true;
        self.sentinel.end()
    }
}

impl Drop for SentinelGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.sentinel.end();
        }
    }
}

/// Returns the default sentinel file path (`%APPDATA%\twinkle-tray-rs\ddc-unstable.json`).
pub fn default_sentinel_path() -> PathBuf {
    if let Some(appdata) = std::env::var_os("APPDATA") {
        return PathBuf::from(appdata)
            .join("twinkle-tray-rs")
            .join("ddc-unstable.json");
    }
    PathBuf::from("ddc-unstable.json")
}
