use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Recorded state in the DDC/CI crash-isolation sentinel file (`ddc-unstable.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentinelState {
    pub active: bool,
    pub monitor_id: String,
    pub operation: String,
    pub timestamp_epoch_ms: u64,
}

#[derive(Debug, Default)]
struct SentinelInner {
    parent_created: bool,
    next_token: u64,
    manual_active: usize,
    active_guards: BTreeMap<u64, SentinelState>,
}

/// Tracks risky DDC/CI driver calls on disk so crashes/hangs are detectable on next launch.
#[derive(Debug, Clone)]
pub struct DdcSentinel {
    path: PathBuf,
    inner: Arc<Mutex<SentinelInner>>,
}

impl DdcSentinel {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            inner: Arc::new(Mutex::new(SentinelInner::default())),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn ensure_parent_dir(&self, inner: &mut SentinelInner) -> io::Result<()> {
        if !inner.parent_created {
            if let Some(parent) = self.path.parent() {
                if !parent.as_os_str().is_empty() {
                    fs::create_dir_all(parent)?;
                }
            }
            inner.parent_created = true;
        }
        Ok(())
    }

    fn write_state(&self, state: &SentinelState) -> io::Result<()> {
        let json = serde_json::to_string(state)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        fs::write(&self.path, json)
    }

    fn remove_file_if_exists(&self) -> io::Result<()> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }

    fn make_state(monitor_id: &str, operation: &str) -> SentinelState {
        let timestamp_epoch_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        SentinelState {
            active: true,
            monitor_id: monitor_id.to_string(),
            operation: operation.to_string(),
            timestamp_epoch_ms,
        }
    }

    /// Writes an active sentinel marker before invoking a DDC/CI driver call.
    pub fn begin(&self, monitor_id: &str, operation: &str) -> io::Result<()> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.ensure_parent_dir(&mut inner)?;
        let state = Self::make_state(monitor_id, operation);
        self.write_state(&state)?;
        inner.manual_active += 1;
        Ok(())
    }

    /// Removes the sentinel marker after a DDC/CI call completes normally.
    /// Keeps the file on disk while any other concurrent operations remain active.
    pub fn end(&self) -> io::Result<()> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.manual_active = inner.manual_active.saturating_sub(1);
        if inner.manual_active == 0 && inner.active_guards.is_empty() {
            self.remove_file_if_exists()
        } else {
            if let Some(remaining) = inner.active_guards.values().next_back() {
                let _ = self.write_state(remaining);
            }
            Ok(())
        }
    }

    fn end_guard(&self, token: u64) -> io::Result<()> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.active_guards.remove(&token);
        if inner.manual_active == 0 && inner.active_guards.is_empty() {
            self.remove_file_if_exists()
        } else {
            if let Some(remaining) = inner.active_guards.values().next_back() {
                let _ = self.write_state(remaining);
            }
            Ok(())
        }
    }

    /// Clears any stale sentinel file and resets active tracking state.
    pub fn clear(&self) -> io::Result<()> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.manual_active = 0;
        inner.active_guards.clear();
        self.remove_file_if_exists()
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

    /// Begins a scoped guard that automatically clears the sentinel on drop
    /// once no other concurrent operations remain active.
    pub fn guard(&self, monitor_id: &str, operation: &str) -> io::Result<SentinelGuard<'_>> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.ensure_parent_dir(&mut inner)?;
        let state = Self::make_state(monitor_id, operation);
        self.write_state(&state)?;
        inner.next_token = inner.next_token.wrapping_add(1);
        let token = inner.next_token;
        inner.active_guards.insert(token, state);
        Ok(SentinelGuard {
            sentinel: self,
            token,
            finished: false,
        })
    }

    /// Returns the number of currently active tracked operations (for diagnostics/tests).
    pub fn active_count(&self) -> usize {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.manual_active + inner.active_guards.len()
    }
}

/// RAII guard that removes the DDC sentinel when dropped (if no other operations are active).
pub struct SentinelGuard<'a> {
    sentinel: &'a DdcSentinel,
    token: u64,
    finished: bool,
}

impl SentinelGuard<'_> {
    pub fn finish(mut self) -> io::Result<()> {
        self.finished = true;
        self.sentinel.end_guard(self.token)
    }
}

impl Drop for SentinelGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.sentinel.end_guard(self.token);
        }
    }
}

/// Returns the default sentinel file path via `StoragePaths::default_paths()`.
pub fn default_sentinel_path() -> PathBuf {
    crate::storage::StoragePaths::default_paths().sentinel_file()
}

/// Persistent quarantine record for a display whose DDC/CI driver crashed `tt-monitor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuarantineEntry {
    pub monitor_id: String,
    pub operation: String,
    pub timestamp_epoch_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct QuarantineFile {
    entries: Vec<QuarantineEntry>,
}

/// Persistent store of quarantined monitor IDs saved alongside `ddc-unstable.json`.
#[derive(Debug, Clone)]
pub struct DdcQuarantine {
    path: PathBuf,
    lock: Arc<Mutex<()>>,
}

impl DdcQuarantine {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Loads all quarantined monitor entries from disk (returning empty on missing/corrupt file).
    pub fn load(&self) -> Vec<QuarantineEntry> {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.read_locked().entries
    }

    /// Returns all currently quarantined monitor IDs.
    pub fn monitor_ids(&self) -> Vec<String> {
        self.load().into_iter().map(|e| e.monitor_id).collect()
    }

    /// Returns `true` if `id` or `key` is currently quarantined.
    pub fn contains(&self, id: &str, key: &str) -> bool {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.read_locked()
            .entries
            .iter()
            .any(|e| e.monitor_id == id || (!key.is_empty() && e.monitor_id == key))
    }

    /// Adds or updates a quarantined monitor ID on disk atomically.
    pub fn add(&self, monitor_id: &str, operation: &str) -> io::Result<QuarantineEntry> {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut data = self.read_locked();
        let timestamp_epoch_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let entry = QuarantineEntry {
            monitor_id: monitor_id.to_string(),
            operation: operation.to_string(),
            timestamp_epoch_ms,
        };
        if let Some(existing) = data.entries.iter_mut().find(|e| e.monitor_id == monitor_id) {
            *existing = entry.clone();
        } else {
            data.entries.push(entry.clone());
        }
        self.write_locked(&data)?;
        Ok(entry)
    }

    /// Removes `monitor_id` from the quarantine list. Returns `true` if an entry was removed.
    pub fn remove(&self, monitor_id: &str) -> io::Result<bool> {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut data = self.read_locked();
        let before = data.entries.len();
        data.entries.retain(|e| e.monitor_id != monitor_id);
        let removed = data.entries.len() != before;
        if removed {
            self.write_locked(&data)?;
        }
        Ok(removed)
    }

    /// Clears all entries from the quarantine list.
    pub fn clear(&self) -> io::Result<()> {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.write_locked(&QuarantineFile::default())
    }

    fn read_locked(&self) -> QuarantineFile {
        crate::storage::TransactionalFileSaver::read_object(&self.path).unwrap_or_default()
    }

    fn write_locked(&self, data: &QuarantineFile) -> io::Result<()> {
        crate::storage::TransactionalFileSaver::write_object(&self.path, data)
    }
}

/// Returns the default quarantine file path via `StoragePaths::default_paths()`.
pub fn default_quarantine_path() -> PathBuf {
    crate::storage::StoragePaths::default_paths().quarantine_file()
}
