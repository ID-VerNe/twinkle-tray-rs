//! Lightweight Windows auto-updater for `twinkle-tray-rs`.
//!
//! Uses native Windows `WinHTTP` and a small pure-Rust SHA-256 implementation
//! with zero `tokio` or `reqwest` dependencies.

pub mod apply;
pub mod http;
pub mod sha256;
pub mod types;
pub mod version;

pub use apply::{render_apply_script, write_apply_script};
pub use http::{check_for_updates, download_and_verify, verify_sha256_file};
pub use sha256::{sha256_file, sha256_hex, Sha256};
pub use types::{
    select_portable_asset, verify_sha256sums_entry, UpdateAsset, UpdateError, UpdateManifest,
    UpdateSignatureInfo, UpdateState, UpdateStatus, DEFAULT_FEED_URL,
};
pub use version::{is_newer, parse_calver};

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "tt-updater-test-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn calver_parsing_handles_prefix_and_suffix() {
        assert_eq!(parse_calver("2026.1229.181200"), Some((2026, 1229, 181200)));
        assert_eq!(
            parse_calver("v2026.1229.181200"),
            Some((2026, 1229, 181200))
        );
        assert_eq!(
            parse_calver(" V2026.1222.202928-rc1 "),
            Some((2026, 1222, 202928))
        );
        assert_eq!(parse_calver("0.1.0"), Some((0, 1, 0)));
    }

    #[test]
    fn calver_parsing_rejects_invalid_strings() {
        assert_eq!(parse_calver(""), None);
        assert_eq!(parse_calver("v"), None);
        assert_eq!(parse_calver("2026.1229"), None);
        assert_eq!(parse_calver("2026.1229.181200.1"), None);
        assert_eq!(parse_calver("2026.12ab.181200"), None);
        assert_eq!(parse_calver("not-a-version"), None);
    }

    #[test]
    fn calver_comparison() {
        assert!(is_newer("v2026.1229.181200", "2026.1222.202928"));
        assert!(is_newer("2026.1229.181200", "0.1.0"));
        assert!(!is_newer("2026.1229.181200", "v2026.1229.181200"));
        assert!(!is_newer("2026.1222.202928", "2026.1229.181200"));
        assert!(!is_newer("invalid", "2026.1229.181200"));
        assert!(!is_newer("2026.1229.181200", "invalid"));
    }

    #[test]
    fn manifest_json_parsing_and_asset_selection() {
        let json = r#"{
            "version": "2026.1229.181200",
            "tag": "v2026.1229.181200",
            "published_at": "2026-12-29T10:12:00Z",
            "notes": "Bug fixes and updater support",
            "assets": [
                {
                    "name": "twinkle-tray-rs-2026.1229.181200-portable-x64.zip",
                    "url": "https://example.com/twinkle-tray-rs-portable.zip",
                    "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                    "size": 123456
                }
            ]
        }"#;
        let manifest: UpdateManifest = serde_json::from_str(json).expect("parse manifest");
        assert_eq!(manifest.version, "2026.1229.181200");
        assert_eq!(manifest.tag, "v2026.1229.181200");
        assert_eq!(manifest.assets.len(), 1);
        let asset = select_portable_asset(&manifest).expect("portable asset");
        assert_eq!(
            asset.name,
            "twinkle-tray-rs-2026.1229.181200-portable-x64.zip"
        );
        assert_eq!(asset.size, 123456);
    }

    #[test]
    fn sha256_vectors_and_file_verification() {
        // FIPS 180-4 test vectors
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let dir = temp_dir("sha");
        let file = dir.join("sample.bin");
        fs::write(&file, b"abc").expect("write sample");

        assert!(verify_sha256_file(
            &file,
            "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"
        )
        .is_ok());

        let err = verify_sha256_file(
            &file,
            "0000000000000000000000000000000000000000000000000000000000000000",
        )
        .expect_err("expected mismatch");
        assert!(matches!(err, UpdateError::ChecksumMismatch { .. }));

        assert!(matches!(
            verify_sha256_file(&file, ""),
            Err(UpdateError::MissingChecksum)
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_state_roundtrip_via_transactional_saver() {
        let dir = temp_dir("state");
        let path = dir.join("update-state.json");
        let state = UpdateState {
            last_check_epoch_ms: 1_767_000_000_000,
            skipped_version: Some("2026.1225.000000".to_string()),
            downloaded_version: Some("2026.1229.181200".to_string()),
            downloaded_path: Some("C:\\tmp\\update.zip".to_string()),
        };
        state.save(&path).expect("save update state");
        let loaded = UpdateState::load(&path);
        assert_eq!(loaded, state);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_script_generation_contains_required_steps() {
        let dir = temp_dir("apply");
        let zip = dir.join("twinkle-tray-rs-update.zip");
        let install_dir = PathBuf::from(r"C:\Users\O'Brien\Apps\TwinkleTrayRs");
        let script_path =
            write_apply_script(&zip, &install_dir, "twinkle-tray-rs.exe", 4242).expect("write ps1");
        let text = fs::read_to_string(&script_path).expect("read ps1");

        assert!(text.contains("Expand-Archive"));
        assert!(text.contains("Wait-Process -Id $TargetPid"));
        assert!(text.contains("$TargetPid = 4242"));
        assert!(text.contains("'twinkle-tray-rs.exe'"));
        assert!(text.contains("'tt-monitor.exe'"));
        assert!(text.contains("Start-Process -FilePath $launchPath"));
        assert!(text.contains("O''Brien"));
        assert!(text.contains("Remove-Item -LiteralPath $ZipPath"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn signed_manifest_deserialization_and_is_signed() {
        let signed_json = r#"{
            "version": "2026.1229.185800",
            "tag": "v2026.1229.185800",
            "assets": [],
            "signed": {
                "sums": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  twinkle-tray-rs.zip\n",
                "sig": "AAAA"
            }
        }"#;
        let signed: UpdateManifest = serde_json::from_str(signed_json).expect("parse signed");
        assert!(signed.is_signed());
        assert_eq!(signed.signed.as_ref().unwrap().sig, "AAAA");

        let unsigned_json = r#"{
            "version": "2026.1229.185800",
            "assets": []
        }"#;
        let unsigned: UpdateManifest = serde_json::from_str(unsigned_json).expect("parse unsigned");
        assert!(!unsigned.is_signed());

        let blank_json = r#"{
            "version": "2026.1229.185800",
            "assets": [],
            "signed": { "sums": "  ", "sig": "" }
        }"#;
        let blank: UpdateManifest = serde_json::from_str(blank_json).expect("parse blank signed");
        assert!(!blank.is_signed());
    }

    #[test]
    fn verify_sha256sums_entry_matches_and_rejects_errors() {
        let sums = "\
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  empty.bin\n\
ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad *twinkle-tray-rs.zip\n";

        assert!(verify_sha256sums_entry(
            sums,
            "twinkle-tray-rs.zip",
            "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"
        )
        .is_ok());

        assert!(matches!(
            verify_sha256sums_entry(
                sums,
                "twinkle-tray-rs.zip",
                "0000000000000000000000000000000000000000000000000000000000000000"
            ),
            Err(UpdateError::ChecksumMismatch { .. })
        ));

        assert!(matches!(
            verify_sha256sums_entry(
                sums,
                "missing.zip",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            ),
            Err(UpdateError::MissingChecksum)
        ));

        assert!(matches!(
            verify_sha256sums_entry(sums, "twinkle-tray-rs.zip", ""),
            Err(UpdateError::MissingChecksum)
        ));
    }
}
