use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// Recorded state in the DDC/CI crash-isolation sentinel file (`ddc-unstable.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentinelState {
    pub active: bool,
    pub monitor_id: String,
    pub operation: String,
    pub timestamp_epoch_ms: u64,
}

#[derive(Debug)]
struct MonitorSlot {
    slot_path: PathBuf,
    file: Option<File>,
    manual_active: usize,
    active_guards: BTreeMap<u64, SentinelState>,
    last_monitor_id: String,
    last_operation: String,
}

impl MonitorSlot {
    fn new(slot_path: PathBuf, monitor_id: String) -> Self {
        Self {
            slot_path,
            file: None,
            manual_active: 0,
            active_guards: BTreeMap::new(),
            last_monitor_id: monitor_id,
            last_operation: String::new(),
        }
    }

    fn total_active(&self) -> usize {
        self.manual_active + self.active_guards.len()
    }

    fn ensure_file(&mut self) -> io::Result<&mut File> {
        if self.file.is_none() {
            if let Some(parent) = self.slot_path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            let file = open_shared_slot_file(&self.slot_path)?;
            self.file = Some(file);
        }
        Ok(self.file.as_mut().expect("slot file just opened"))
    }

    fn write_in_place(&mut self, state: &SentinelState) -> io::Result<()> {
        let json = serde_json::to_string(state)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        let bytes = json.as_bytes();
        let file = self.ensure_file()?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(bytes)?;
        file.set_len(bytes.len() as u64)?;
        file.flush()
    }

    fn write_inactive(&mut self) -> io::Result<()> {
        let timestamp_epoch_ms = now_epoch_ms();
        let state = SentinelState {
            active: false,
            monitor_id: self.last_monitor_id.clone(),
            operation: self.last_operation.clone(),
            timestamp_epoch_ms,
        };
        self.write_in_place(&state)
    }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn slot_dir_for(path: &Path) -> PathBuf {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("ddc-unstable");
    let dir_name = format!("{stem}.slots");
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(dir_name),
        _ => PathBuf::from(dir_name),
    }
}

fn slot_filename_for(monitor_id: &str) -> String {
    let h1 = fnv1a_64(monitor_id.as_bytes());
    let mut salted = Vec::with_capacity(monitor_id.len() + 8);
    salted.extend_from_slice(b"tt-slot:");
    salted.extend_from_slice(monitor_id.as_bytes());
    let h2 = fnv1a_64(&salted);
    format!("slot-{h1:016x}{h2:016x}.json")
}

fn open_shared_slot_file(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x0000_0001;
        const FILE_SHARE_WRITE: u32 = 0x0000_0002;
        const FILE_SHARE_DELETE: u32 = 0x0000_0004;
        opts.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
    }
    opts.open(path)
}

fn parse_active_states_from_str(raw: &str, out: &mut Vec<SentinelState>) {
    if let Ok(state) = serde_json::from_str::<SentinelState>(raw) {
        if state.active {
            out.push(state);
        }
        return;
    }
    if let Ok(states) = serde_json::from_str::<Vec<SentinelState>>(raw) {
        for state in states {
            if state.active {
                out.push(state);
            }
        }
    }
}

/// Tracks risky DDC/CI driver calls on disk so crashes/hangs are detectable on next launch.
///
/// Uses per-monitor partitioned synchronization (`RwLock<HashMap<String, Arc<Mutex<MonitorSlot>>>>`)
/// and persistent slot file handles with in-place overwrites to avoid cross-monitor lock
/// contention and per-tick file creation/deletion churn.
#[derive(Debug, Clone)]
pub struct DdcSentinel {
    path: PathBuf,
    slot_dir: PathBuf,
    slots: Arc<RwLock<HashMap<String, Arc<Mutex<MonitorSlot>>>>>,
    manual_stack: Arc<Mutex<Vec<String>>>,
    next_token: Arc<AtomicU64>,
    total_active: Arc<AtomicUsize>,
}

impl DdcSentinel {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let slot_dir = slot_dir_for(&path);
        Self {
            path,
            slot_dir,
            slots: Arc::new(RwLock::new(HashMap::new())),
            manual_stack: Arc::new(Mutex::new(Vec::new())),
            next_token: Arc::new(AtomicU64::new(0)),
            total_active: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the sibling directory used for per-monitor persistent sentinel slot files.
    pub fn slot_dir(&self) -> &Path {
        &self.slot_dir
    }

    fn slot_for(&self, monitor_id: &str) -> Arc<Mutex<MonitorSlot>> {
        if let Some(slot) = self
            .slots
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(monitor_id)
            .cloned()
        {
            return slot;
        }
        let mut map = self.slots.write().unwrap_or_else(|p| p.into_inner());
        map.entry(monitor_id.to_string())
            .or_insert_with(|| {
                let slot_path = self.slot_dir.join(slot_filename_for(monitor_id));
                Arc::new(Mutex::new(MonitorSlot::new(
                    slot_path,
                    monitor_id.to_string(),
                )))
            })
            .clone()
    }

    fn remove_legacy_file_if_exists(&self) -> io::Result<()> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }

    fn make_state(monitor_id: &str, operation: &str) -> SentinelState {
        SentinelState {
            active: true,
            monitor_id: monitor_id.to_string(),
            operation: operation.to_string(),
            timestamp_epoch_ms: now_epoch_ms(),
        }
    }

    /// Writes an active sentinel marker before invoking a DDC/CI driver call.
    pub fn begin(&self, monitor_id: &str, operation: &str) -> io::Result<()> {
        let slot = self.slot_for(monitor_id);
        let state = Self::make_state(monitor_id, operation);
        {
            let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
            guard.last_monitor_id = state.monitor_id.clone();
            guard.last_operation = state.operation.clone();
            guard.write_in_place(&state)?;
            guard.manual_active += 1;
        }
        self.manual_stack
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(monitor_id.to_string());
        self.total_active.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// Marks the most recent manual `begin()` call as finished.
    /// Keeps the slot active while any other concurrent operations on that monitor remain active.
    pub fn end(&self) -> io::Result<()> {
        let monitor_id = {
            let mut stack = self.manual_stack.lock().unwrap_or_else(|p| p.into_inner());
            stack.pop()
        };
        let Some(monitor_id) = monitor_id else {
            return Ok(());
        };
        let slot = self.slot_for(&monitor_id);
        let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
        if guard.manual_active > 0 {
            guard.manual_active -= 1;
            self.total_active.fetch_sub(1, Ordering::SeqCst);
        }
        if guard.total_active() == 0 {
            guard.write_inactive()
        } else if let Some(remaining) = guard.active_guards.values().next_back().cloned() {
            guard.write_in_place(&remaining)
        } else {
            Ok(())
        }
    }

    fn end_guard(&self, slot: &Arc<Mutex<MonitorSlot>>, token: u64) -> io::Result<()> {
        let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
        if guard.active_guards.remove(&token).is_some() {
            self.total_active.fetch_sub(1, Ordering::SeqCst);
        }
        if guard.total_active() == 0 {
            guard.write_inactive()
        } else if let Some(remaining) = guard.active_guards.values().next_back().cloned() {
            guard.write_in_place(&remaining)
        } else {
            Ok(())
        }
    }

    /// Clears any stale sentinel files (per-monitor slots and legacy file) and resets active tracking state.
    pub fn clear(&self) -> io::Result<()> {
        self.manual_stack
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        {
            let slots = self.slots.read().unwrap_or_else(|p| p.into_inner());
            for slot in slots.values() {
                let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
                guard.manual_active = 0;
                guard.active_guards.clear();
                let _ = guard.write_inactive();
                guard.file = None;
            }
        }
        self.total_active.store(0, Ordering::SeqCst);

        if let Ok(entries) = fs::read_dir(&self.slot_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("json") {
                    let _ = fs::remove_file(&path);
                }
            }
        }
        self.remove_legacy_file_if_exists()
    }

    /// Scans all per-monitor slot files and the legacy `self.path` file, returning every
    /// `SentinelState` where `active == true`.
    pub fn active_previous_run_states(&self) -> Vec<SentinelState> {
        let mut active = Vec::new();
        if let Ok(entries) = fs::read_dir(&self.slot_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("json")
                    && let Ok(raw) = fs::read_to_string(&path)
                {
                    parse_active_states_from_str(&raw, &mut active);
                }
            }
        }
        if let Ok(raw) = fs::read_to_string(&self.path) {
            parse_active_states_from_str(&raw, &mut active);
        }
        active.sort_by(|a, b| {
            a.timestamp_epoch_ms
                .cmp(&b.timestamp_epoch_ms)
                .then_with(|| a.monitor_id.cmp(&b.monitor_id))
        });
        active
    }

    /// Returns `Some(state)` with the most recent active sentinel if the previous run left
    /// any active sentinel behind.
    pub fn was_previous_run_unstable(&self) -> Option<SentinelState> {
        self.active_previous_run_states().into_iter().last()
    }

    /// Begins a scoped guard that automatically marks the monitor's sentinel slot inactive on drop
    /// once no other concurrent operations on that monitor remain active.
    pub fn guard(&self, monitor_id: &str, operation: &str) -> io::Result<SentinelGuard<'_>> {
        let slot = self.slot_for(monitor_id);
        let state = Self::make_state(monitor_id, operation);
        let token = self
            .next_token
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        {
            let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
            guard.last_monitor_id = state.monitor_id.clone();
            guard.last_operation = state.operation.clone();
            guard.write_in_place(&state)?;
            guard.active_guards.insert(token, state);
        }
        self.total_active.fetch_add(1, Ordering::SeqCst);
        Ok(SentinelGuard {
            sentinel: self,
            slot,
            token,
            finished: false,
        })
    }

    /// Returns the number of currently active tracked operations (for diagnostics/tests).
    pub fn active_count(&self) -> usize {
        self.total_active.load(Ordering::SeqCst)
    }
}

/// RAII guard that marks the monitor's DDC sentinel slot inactive when dropped
/// (once no other operations on that monitor are active).
pub struct SentinelGuard<'a> {
    sentinel: &'a DdcSentinel,
    slot: Arc<Mutex<MonitorSlot>>,
    token: u64,
    finished: bool,
}

impl SentinelGuard<'_> {
    pub fn finish(mut self) -> io::Result<()> {
        self.finished = true;
        self.sentinel.end_guard(&self.slot, self.token)
    }
}

impl Drop for SentinelGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.sentinel.end_guard(&self.slot, self.token);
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
