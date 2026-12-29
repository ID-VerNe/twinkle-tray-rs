use serde::de::DeserializeOwned;
use serde::Serialize;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
const RENAME_BACKOFF_MS: [u64; 5] = [20, 40, 80, 120, 200];

/// Atomic file reader/writer with Windows rename retry backoff and temp-file cleanup.
///
/// Writes go to a unique sibling temporary file, flush and `sync_all()`, and then
/// atomically rename over the target path. Zero async runtime or UUID dependencies.
#[derive(Debug, Default, Clone, Copy)]
pub struct TransactionalFileSaver;

impl TransactionalFileSaver {
    /// Reads UTF-8 text from `path`.
    pub fn read_text(path: &Path) -> io::Result<String> {
        fs::read_to_string(path)
    }

    /// Atomically writes UTF-8 text to `path`, creating parent directories if needed.
    pub fn write_text(path: &Path, content: &str) -> io::Result<()> {
        Self::write_bytes(path, content.as_bytes())
    }

    /// Atomically writes raw bytes to `path`, creating parent directories if needed.
    pub fn write_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
        let parent = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        fs::create_dir_all(parent)?;

        let tmp_path = Self::unique_temp_path(parent, path);
        let write_result = (|| -> io::Result<()> {
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&tmp_path)?;
            file.write_all(bytes)?;
            file.flush()?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        if let Err(err) = Self::rename_with_retry(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        Ok(())
    }

    /// Reads and deserializes a JSON object from `path`.
    pub fn read_object<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
        let text = Self::read_text(path)?;
        serde_json::from_str(&text).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
    }

    /// Serializes `value` as pretty JSON and writes it atomically to `path`.
    pub fn write_object<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
        let json = serde_json::to_string_pretty(value)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        Self::write_text(path, &json)
    }

    fn unique_temp_path(parent: &Path, target: &Path) -> PathBuf {
        let file_name = target
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file");
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        parent.join(format!(".{file_name}.{pid}.{nanos}.{seq}.tmp"))
    }

    fn rename_with_retry(src: &Path, dst: &Path) -> io::Result<()> {
        let mut last_err = None;
        for delay_ms in RENAME_BACKOFF_MS {
            match fs::rename(src, dst) {
                Ok(()) => return Ok(()),
                Err(err) => {
                    last_err = Some(err);
                    thread::sleep(Duration::from_millis(delay_ms));
                }
            }
        }
        match fs::rename(src, dst) {
            Ok(()) => Ok(()),
            Err(err) => Err(last_err.unwrap_or(err)),
        }
    }
}
