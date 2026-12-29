use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Centralized application storage paths modeled after `abdm-rs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoragePaths {
    pub base_dir: PathBuf,
    portable: bool,
}

impl StoragePaths {
    /// Creates a `StoragePaths` rooted at `base_dir`.
    pub fn new(base_dir: impl Into<PathBuf>) -> Self {
        Self {
            base_dir: base_dir.into(),
            portable: false,
        }
    }

    /// Creates a `StoragePaths` rooted at `base_dir` with explicit portable mode flag.
    pub fn with_portable(base_dir: impl Into<PathBuf>, portable: bool) -> Self {
        Self {
            base_dir: base_dir.into(),
            portable,
        }
    }

    /// Resolves default paths:
    /// - If `<exe_dir>/portable` exists, uses `<exe_dir>/data` (portable mode).
    /// - Otherwise uses `%LOCALAPPDATA%\TwinkleTrayRs` on Windows.
    /// - Falls back to `std::env::temp_dir().join("TwinkleTrayRs")`.
    pub fn default_paths() -> Self {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                if Self::is_portable_exe_dir(dir) {
                    return Self::with_portable(dir.join("data"), true);
                }
            }
        }

        if let Some(local_appdata) = std::env::var_os("LOCALAPPDATA") {
            return Self::with_portable(PathBuf::from(local_appdata).join("TwinkleTrayRs"), false);
        }

        if let Some(appdata) = std::env::var_os("APPDATA") {
            return Self::with_portable(PathBuf::from(appdata).join("TwinkleTrayRs"), false);
        }

        Self::with_portable(std::env::temp_dir().join("TwinkleTrayRs"), false)
    }

    /// Checks whether an executable directory contains the `portable` marker file or directory.
    pub fn is_portable_exe_dir(exe_dir: &Path) -> bool {
        exe_dir.join("portable").exists()
    }

    /// Returns true if this instance is using portable storage (`<exe_dir>/data`).
    pub fn is_portable(&self) -> bool {
        self.portable
    }

    pub fn settings_file(&self) -> PathBuf {
        self.base_dir.join("settings.json")
    }

    pub fn known_displays_file(&self) -> PathBuf {
        self.base_dir.join("known-displays.json")
    }

    pub fn update_state_file(&self) -> PathBuf {
        self.base_dir.join("update-state.json")
    }

    pub fn sentinel_file(&self) -> PathBuf {
        self.base_dir.join("ddc-unstable.json")
    }

    pub fn quarantine_file(&self) -> PathBuf {
        self.base_dir.join("ddc-quarantine.json")
    }

    pub fn updates_dir(&self) -> PathBuf {
        self.base_dir.join("updates")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.base_dir.join("logs")
    }

    pub fn log_file(&self) -> PathBuf {
        self.logs_dir().join("twinkle-tray-rs.log")
    }

    /// Ensures base, updates, and logs directories exist.
    pub fn ensure_dirs(&self) -> io::Result<()> {
        fs::create_dir_all(&self.base_dir)?;
        fs::create_dir_all(self.updates_dir())?;
        fs::create_dir_all(self.logs_dir())?;
        Ok(())
    }
}
