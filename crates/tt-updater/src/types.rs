//! Updater manifest, persistent state, runtime status, and error types.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tt_core::storage::{StoragePaths, TransactionalFileSaver};

/// Default GitHub Releases manifest feed URL.
pub const DEFAULT_FEED_URL: &str =
    "https://github.com/ID-VerNe/twinkle-tray-rs/releases/latest/download/update.json";

/// Optional Ed25519 signature metadata emitted by `scripts/generate_update_manifest.py`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateSignatureInfo {
    pub sums: String,
    pub sig: String,
}

/// Release update manifest published as `update.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateManifest {
    pub version: String,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub published_at: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub assets: Vec<UpdateAsset>,
    #[serde(default)]
    pub signed: Option<UpdateSignatureInfo>,
}

impl UpdateManifest {
    /// Returns `true` when the manifest carries non-empty `SHA256SUMS` and signature fields.
    pub fn is_signed(&self) -> bool {
        self.signed
            .as_ref()
            .is_some_and(|s| !s.sums.trim().is_empty() && !s.sig.trim().is_empty())
    }
}

/// Downloadable release artifact entry inside [`UpdateManifest`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateAsset {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
}

/// Persistent updater state stored in `update-state.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct UpdateState {
    pub last_check_epoch_ms: u64,
    pub skipped_version: Option<String>,
    pub downloaded_version: Option<String>,
    pub downloaded_path: Option<String>,
}

impl UpdateState {
    /// Loads updater state from `path` via [`TransactionalFileSaver`], returning
    /// [`Default::default`] if the file does not exist or cannot be parsed.
    pub fn load(path: &Path) -> Self {
        TransactionalFileSaver::read_object::<Self>(path).unwrap_or_default()
    }

    /// Loads updater state from [`StoragePaths::update_state_file`].
    pub fn load_default() -> Self {
        Self::load(&StoragePaths::default_paths().update_state_file())
    }

    /// Atomically persists updater state to `path` via [`TransactionalFileSaver`].
    pub fn save(&self, path: &Path) -> Result<(), UpdateError> {
        TransactionalFileSaver::write_object(path, self).map_err(|e| UpdateError::Io(e.to_string()))
    }

    /// Atomically persists updater state to [`StoragePaths::update_state_file`].
    pub fn save_default(&self) -> Result<(), UpdateError> {
        let paths = StoragePaths::default_paths();
        let _ = paths.ensure_dirs();
        self.save(&paths.update_state_file())
    }
}

/// Runtime update status for UI rendering.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    UpToDate {
        current: String,
    },
    Available {
        manifest: UpdateManifest,
    },
    Downloading {
        version: String,
        percent: u8,
    },
    ReadyToInstall {
        version: String,
        path: PathBuf,
    },
    Error(String),
}

/// Errors produced by `tt-updater`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    InvalidUrl(String),
    Http { status: u16, message: String },
    Network(String),
    Json(String),
    ChecksumMismatch { expected: String, actual: String },
    MissingChecksum,
    SizeMismatch { expected: u64, actual: u64 },
    Io(String),
    UnsupportedPlatform,
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(msg) => write!(f, "invalid URL: {msg}"),
            Self::Http { status, message } => write!(f, "HTTP {status}: {message}"),
            Self::Network(msg) => write!(f, "network error: {msg}"),
            Self::Json(msg) => write!(f, "invalid manifest JSON: {msg}"),
            Self::ChecksumMismatch { expected, actual } => {
                write!(f, "SHA-256 mismatch: expected {expected}, got {actual}")
            }
            Self::MissingChecksum => write!(f, "asset is missing a SHA-256 checksum"),
            Self::SizeMismatch { expected, actual } => {
                write!(f, "file size mismatch: expected {expected}, got {actual}")
            }
            Self::Io(msg) => write!(f, "I/O error: {msg}"),
            Self::UnsupportedPlatform => {
                write!(f, "WinHTTP updater client is only supported on Windows")
            }
        }
    }
}

impl std::error::Error for UpdateError {}

impl From<std::io::Error> for UpdateError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

/// Validates that `sums_text` (standard `SHA256SUMS` format: `<hex>  <name>` or `<hex> *<name>`)
/// contains an entry for `asset_name` matching `expected_sha256` (case-insensitive).
pub fn verify_sha256sums_entry(
    sums_text: &str,
    asset_name: &str,
    expected_sha256: &str,
) -> Result<(), UpdateError> {
    let expected = expected_sha256.trim().to_ascii_lowercase();
    if expected.is_empty() {
        return Err(UpdateError::MissingChecksum);
    }

    let target = asset_name.trim();
    if target.is_empty() {
        return Err(UpdateError::MissingChecksum);
    }

    for raw_line in sums_text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(hash), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let clean_name = name.trim_start_matches('*');
        if clean_name == target {
            if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(UpdateError::ChecksumMismatch {
                    expected,
                    actual: hash.to_ascii_lowercase(),
                });
            }
            let actual = hash.to_ascii_lowercase();
            if actual == expected {
                return Ok(());
            }
            return Err(UpdateError::ChecksumMismatch { expected, actual });
        }
    }

    Err(UpdateError::MissingChecksum)
}

/// Selects the preferred portable zip asset from a release manifest.
pub fn select_portable_asset(manifest: &UpdateManifest) -> Option<&UpdateAsset> {
    manifest
        .assets
        .iter()
        .find(|a| {
            let lower = a.name.to_ascii_lowercase();
            lower.ends_with(".zip") && lower.contains("portable")
        })
        .or_else(|| {
            manifest
                .assets
                .iter()
                .find(|a| a.name.to_ascii_lowercase().ends_with(".zip"))
        })
        .or_else(|| manifest.assets.first())
}

/// Restricts an asset filename to a safe single path segment.
pub(crate) fn sanitize_asset_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        "twinkle-tray-rs-update.zip".to_string()
    } else {
        trimmed.to_string()
    }
}
