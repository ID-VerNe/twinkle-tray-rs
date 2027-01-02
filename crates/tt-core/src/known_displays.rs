//! Persistent per-monitor last-known manual brightness storage (`known-displays.json`).

use crate::monitor::MonitorInfo;
use crate::storage::{StoragePaths, TransactionalFileSaver};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Returns the stable persistence key for `monitor`: `monitor.key` if non-empty,
/// falling back to `monitor.id`.
pub fn known_display_key(monitor: &MonitorInfo) -> &str {
    if !monitor.key.is_empty() {
        &monitor.key
    } else {
        &monitor.id
    }
}

/// Looks up the saved brightness level (`0..=100`) for `monitor` by stable `key`,
/// falling back to `id`.
pub fn lookup_known_brightness(map: &BTreeMap<String, u8>, monitor: &MonitorInfo) -> Option<u8> {
    if !monitor.key.is_empty()
        && let Some(&val) = map.get(&monitor.key)
    {
        return Some(val.min(100));
    }
    map.get(&monitor.id).map(|&val| val.min(100))
}

/// Loads `known-displays.json` into a `BTreeMap<String, u8>` (clamped to `0..=100`).
/// Missing or corrupt files safely fall back to an empty map without failing startup.
pub fn load_known_displays(path: &Path) -> BTreeMap<String, u8> {
    let Ok(raw) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let Ok(mut map) = serde_json::from_str::<BTreeMap<String, u8>>(&raw) else {
        return BTreeMap::new();
    };
    for v in map.values_mut() {
        *v = (*v).min(100);
    }
    map
}

/// Atomically persists `known-displays.json` via [`TransactionalFileSaver`].
pub fn save_known_displays(path: &Path, map: &BTreeMap<String, u8>) -> io::Result<()> {
    let clamped: BTreeMap<&String, u8> = map.iter().map(|(k, &v)| (k, v.min(100))).collect();
    let json = serde_json::to_string_pretty(&clamped)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    TransactionalFileSaver::write_bytes(path, json.as_bytes())
}

/// Resolves the default `known-displays.json` path via [`StoragePaths::default_paths`].
pub fn default_known_displays_path() -> PathBuf {
    StoragePaths::default_paths().known_displays_file()
}

struct KnownDisplaysWriterState {
    pending: Option<BTreeMap<String, u8>>,
    deadline: Option<Instant>,
    flush_requested: bool,
    shutdown: bool,
}

/// Background debounced writer for `known-displays.json` so rapid slider drags
/// coalesce into atomic disk writes without blocking the UI thread.
pub struct KnownDisplaysWriter {
    state: Arc<(Mutex<KnownDisplaysWriterState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
    debounce: Duration,
}

impl KnownDisplaysWriter {
    pub fn spawn(path: PathBuf, debounce: Duration) -> Self {
        let state = Arc::new((
            Mutex::new(KnownDisplaysWriterState {
                pending: None,
                deadline: None,
                flush_requested: false,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let state_bg = Arc::clone(&state);
        let handle = thread::Builder::new()
            .name("tt-known-displays-writer".to_string())
            .spawn(move || Self::worker_loop(path, state_bg))
            .ok();
        Self {
            state,
            handle,
            debounce,
        }
    }

    fn worker_loop(path: PathBuf, state: Arc<(Mutex<KnownDisplaysWriterState>, Condvar)>) {
        let (lock, cv) = &*state;
        loop {
            let to_write = {
                let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
                loop {
                    if guard.shutdown {
                        if let Some(map) = guard.pending.take() {
                            break Some(map);
                        }
                        return;
                    }
                    if guard.pending.is_none() {
                        guard = cv.wait(guard).unwrap_or_else(|p| p.into_inner());
                        continue;
                    }
                    if guard.flush_requested {
                        guard.flush_requested = false;
                        guard.deadline = None;
                        break guard.pending.take();
                    }
                    let now = Instant::now();
                    if let Some(deadline) = guard.deadline {
                        if now >= deadline {
                            guard.deadline = None;
                            break guard.pending.take();
                        }
                        let wait_for = deadline.saturating_duration_since(now);
                        let (g, _) = cv
                            .wait_timeout(guard, wait_for)
                            .unwrap_or_else(|p| p.into_inner());
                        guard = g;
                    } else {
                        break guard.pending.take();
                    }
                }
            };

            if let Some(map) = to_write {
                let _ = save_known_displays(&path, &map);
            }
        }
    }

    /// Schedules a debounced write of `map`.
    pub fn schedule(&self, map: BTreeMap<String, u8>) {
        let (lock, cv) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        guard.pending = Some(map);
        guard.deadline = Some(Instant::now() + self.debounce);
        cv.notify_one();
    }

    /// Requests an immediate flush and joins the writer thread.
    pub fn shutdown(&mut self) {
        {
            let (lock, cv) = &*self.state;
            let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
            guard.flush_requested = true;
            guard.shutdown = true;
            cv.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for KnownDisplaysWriter {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tt-known-displays-{}-{}", std::process::id(), name));
        let _ = fs::create_dir_all(&dir);
        dir.join("known-displays.json")
    }

    #[test]
    fn roundtrip_and_clamping_work() {
        let path = temp_path("roundtrip");
        let _ = fs::remove_file(&path);
        let mut map = BTreeMap::new();
        map.insert("mon-key-1".to_string(), 72);
        map.insert("mon-key-2".to_string(), 150);
        save_known_displays(&path, &map).expect("save succeeds");

        let loaded = load_known_displays(&path);
        assert_eq!(loaded.get("mon-key-1"), Some(&72));
        assert_eq!(loaded.get("mon-key-2"), Some(&100));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn corrupt_or_missing_file_falls_back_to_empty() {
        let missing = temp_path("missing");
        let _ = fs::remove_file(&missing);
        assert!(load_known_displays(&missing).is_empty());

        let corrupt = temp_path("corrupt");
        fs::write(&corrupt, "{not valid json!!!").expect("write corrupt");
        assert!(load_known_displays(&corrupt).is_empty());
        let _ = fs::remove_file(&corrupt);
    }

    #[test]
    fn known_display_key_prefers_key_and_falls_back_to_id() {
        let mut m = MonitorInfo {
            id: "id-1".to_string(),
            key: "stable-key-1".to_string(),
            ..Default::default()
        };
        assert_eq!(known_display_key(&m), "stable-key-1");

        let mut map = BTreeMap::new();
        map.insert("id-1".to_string(), 40);
        assert_eq!(lookup_known_brightness(&map, &m), Some(40));
        map.insert("stable-key-1".to_string(), 85);
        assert_eq!(lookup_known_brightness(&map, &m), Some(85));

        m.key.clear();
        assert_eq!(known_display_key(&m), "id-1");
        assert_eq!(lookup_known_brightness(&map, &m), Some(40));
    }

    #[test]
    fn writer_coalesces_and_flushes_on_shutdown() {
        let path = temp_path("writer");
        let _ = fs::remove_file(&path);
        {
            let mut writer = KnownDisplaysWriter::spawn(path.clone(), Duration::from_millis(50));
            let mut m1 = BTreeMap::new();
            m1.insert("k1".to_string(), 20);
            writer.schedule(m1);

            let mut m2 = BTreeMap::new();
            m2.insert("k1".to_string(), 65);
            writer.schedule(m2);
            writer.shutdown();
        }
        let loaded = load_known_displays(&path);
        assert_eq!(loaded.get("k1"), Some(&65));
        let _ = fs::remove_file(&path);
    }
}
