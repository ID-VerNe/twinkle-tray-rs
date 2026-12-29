//! Blocking HTTPS client backed by native Windows `WinHTTP` (zero tokio/reqwest).

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::sha256::{sha256_file, Sha256};
use crate::types::{sanitize_asset_name, UpdateAsset, UpdateError, UpdateManifest};
use crate::version::is_newer;

/// Verifies that `path`'s SHA-256 matches `expected_hex` (case-insensitive).
pub fn verify_sha256_file(path: &Path, expected_hex: &str) -> Result<(), UpdateError> {
    let expected = expected_hex.trim().to_ascii_lowercase();
    if expected.is_empty() {
        return Err(UpdateError::MissingChecksum);
    }
    let actual = sha256_file(path)?;
    if actual != expected {
        return Err(UpdateError::ChecksumMismatch { expected, actual });
    }
    Ok(())
}

/// Checks `feed_url` for a release newer than `current_version`.
///
/// Blocking network call intended to run on a background thread.
pub fn check_for_updates(
    feed_url: &str,
    current_version: &str,
) -> Result<Option<UpdateManifest>, UpdateError> {
    let mut body = Vec::new();
    let status = winhttp_get(feed_url, "application/json", None, |chunk, _| {
        body.extend_from_slice(chunk);
        Ok(())
    })?;
    if !(200..300).contains(&status) {
        return Err(UpdateError::Http {
            status,
            message: format!("manifest request failed for {feed_url}"),
        });
    }
    let text = String::from_utf8(body).map_err(|e| UpdateError::Json(e.to_string()))?;
    let manifest: UpdateManifest =
        serde_json::from_str(&text).map_err(|e| UpdateError::Json(e.to_string()))?;

    let candidate = if manifest.version.trim().is_empty() {
        manifest.tag.as_str()
    } else {
        manifest.version.as_str()
    };

    if is_newer(candidate, current_version) {
        Ok(Some(manifest))
    } else {
        Ok(None)
    }
}

/// Downloads `asset` into `dest_dir`, verifies its size (if non-zero) and SHA-256 digest,
/// and atomically renames the `.part` file into place.
///
/// Reuses an existing file if its size and SHA-256 already match.
pub fn download_and_verify(
    asset: &UpdateAsset,
    dest_dir: &Path,
    on_progress: impl Fn(u8),
) -> Result<PathBuf, UpdateError> {
    let expected_sha = asset.sha256.trim().to_ascii_lowercase();
    if expected_sha.is_empty() {
        return Err(UpdateError::MissingChecksum);
    }

    fs::create_dir_all(dest_dir)?;
    let filename = sanitize_asset_name(&asset.name);
    let dest = dest_dir.join(&filename);

    if dest.is_file() {
        let size_ok = asset.size == 0
            || fs::metadata(&dest)
                .map(|m| m.len() == asset.size)
                .unwrap_or(false);
        if size_ok && verify_sha256_file(&dest, &expected_sha).is_ok() {
            on_progress(100);
            return Ok(dest);
        }
        let _ = fs::remove_file(&dest);
    }

    let part = dest_dir.join(format!("{filename}.part"));
    let mut file = File::create(&part)?;
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut last_percent: Option<u8> = None;

    let result = winhttp_get(
        &asset.url,
        "application/octet-stream",
        Some(asset.size),
        |chunk, content_len| {
            file.write_all(chunk).map_err(|e| UpdateError::Io(e.to_string()))?;
            hasher.update(chunk);
            downloaded = downloaded.saturating_add(chunk.len() as u64);

            let total = if content_len > 0 {
                content_len
            } else {
                asset.size
            };
            if total > 0 {
                let pct = ((downloaded.saturating_mul(100)) / total).min(100) as u8;
                if last_percent != Some(pct) {
                    last_percent = Some(pct);
                    on_progress(pct);
                }
            }
            Ok(())
        },
    );

    drop(file);

    let status = match result {
        Ok(s) => s,
        Err(e) => {
            let _ = fs::remove_file(&part);
            return Err(e);
        }
    };

    if !(200..300).contains(&status) {
        let _ = fs::remove_file(&part);
        return Err(UpdateError::Http {
            status,
            message: format!("download failed for {}", asset.url),
        });
    }

    if asset.size > 0 && downloaded != asset.size {
        let _ = fs::remove_file(&part);
        return Err(UpdateError::SizeMismatch {
            expected: asset.size,
            actual: downloaded,
        });
    }

    let actual_sha = hasher.finalize_hex();
    if actual_sha != expected_sha {
        let _ = fs::remove_file(&part);
        return Err(UpdateError::ChecksumMismatch {
            expected: expected_sha,
            actual: actual_sha,
        });
    }

    if dest.exists() {
        let _ = fs::remove_file(&dest);
    }
    if let Err(e) = fs::rename(&part, &dest) {
        if e.kind() == io::ErrorKind::AlreadyExists {
            let _ = fs::remove_file(&dest);
            fs::rename(&part, &dest)?;
        } else {
            let _ = fs::remove_file(&part);
            return Err(UpdateError::Io(e.to_string()));
        }
    }

    if last_percent != Some(100) {
        on_progress(100);
    }
    Ok(dest)
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedUrl {
    is_https: bool,
    host: String,
    port: u16,
    path_and_query: String,
}

fn parse_url(raw: &str) -> Result<ParsedUrl, UpdateError> {
    let trimmed = raw.trim();
    let (is_https, rest, default_port) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r, 443u16)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r, 80u16)
    } else {
        return Err(UpdateError::InvalidUrl(format!(
            "unsupported scheme in {trimmed}"
        )));
    };

    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };

    if authority.is_empty() {
        return Err(UpdateError::InvalidUrl(format!("missing host in {trimmed}")));
    }

    let (host, port) = if let Some(colon) = authority.rfind(':') {
        let port_str = &authority[colon + 1..];
        let port: u16 = port_str
            .parse()
            .map_err(|_| UpdateError::InvalidUrl(format!("invalid port in {trimmed}")))?;
        (authority[..colon].to_string(), port)
    } else {
        (authority.to_string(), default_port)
    };

    Ok(ParsedUrl {
        is_https,
        host,
        port,
        path_and_query,
    })
}

#[cfg(windows)]
fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
struct WinHttpHandle(*mut core::ffi::c_void);

#[cfg(windows)]
impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = windows::Win32::Networking::WinHttp::WinHttpCloseHandle(self.0);
            }
        }
    }
}

#[cfg(windows)]
fn winhttp_get(
    url: &str,
    accept: &str,
    _expected_len: Option<u64>,
    mut on_chunk: impl FnMut(&[u8], u64) -> Result<(), UpdateError>,
) -> Result<u16, UpdateError> {
    use windows::core::PCWSTR;
    use windows::Win32::Networking::WinHttp::{
        WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
        WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
        WinHttpSetOption, WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY,
        WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS, WINHTTP_QUERY_CONTENT_LENGTH,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    };

    let parsed = parse_url(url)?;
    let user_agent = to_wide("twinkle-tray-rs-updater/1.0");
    let host = to_wide(&parsed.host);
    let verb = to_wide("GET");
    let target = to_wide(&parsed.path_and_query);
    let accept_w = to_wide(accept);
    let accept_list = [PCWSTR(accept_w.as_ptr()), PCWSTR::null()];

    unsafe {
        let session = WinHttpOpen(
            PCWSTR(user_agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err(UpdateError::Network(
                std::io::Error::last_os_error().to_string(),
            ));
        }
        let session = WinHttpHandle(session);

        // 10s resolve/connect, 30s send/receive timeouts
        let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 30_000, 30_000);

        let connect = WinHttpConnect(session.0, PCWSTR(host.as_ptr()), parsed.port, 0);
        if connect.is_null() {
            return Err(UpdateError::Network(
                std::io::Error::last_os_error().to_string(),
            ));
        }
        let connect = WinHttpHandle(connect);

        let flags = if parsed.is_https {
            WINHTTP_FLAG_SECURE
        } else {
            windows::Win32::Networking::WinHttp::WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        let request = WinHttpOpenRequest(
            connect.0,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            accept_list.as_ptr(),
            flags,
        );
        if request.is_null() {
            return Err(UpdateError::Network(
                std::io::Error::last_os_error().to_string(),
            ));
        }
        let request = WinHttpHandle(request);

        let redirect_policy = WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS;
        let policy_bytes = redirect_policy.to_ne_bytes();
        let _ = WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&policy_bytes),
        );

        WinHttpSendRequest(request.0, None, None, 0, 0, 0)
            .map_err(|e| UpdateError::Network(e.to_string()))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|e| UpdateError::Network(e.to_string()))?;

        let mut status_code: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast()),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .map_err(|e| UpdateError::Network(e.to_string()))?;

        let mut content_length: u64 = 0;
        let mut cl_buf = [0u16; 32];
        let mut cl_len = (cl_buf.len() * std::mem::size_of::<u16>()) as u32;
        if WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_CONTENT_LENGTH,
            PCWSTR::null(),
            Some(cl_buf.as_mut_ptr().cast()),
            &mut cl_len,
            std::ptr::null_mut(),
        )
        .is_ok()
        {
            let chars = (cl_len as usize) / std::mem::size_of::<u16>();
            if let Ok(s) = String::from_utf16(&cl_buf[..chars]) {
                content_length = s.trim().trim_end_matches('\0').parse().unwrap_or(0);
            }
        }

        let mut buf = [0u8; 64 * 1024];
        loop {
            let mut available: u32 = 0;
            WinHttpQueryDataAvailable(request.0, &mut available)
                .map_err(|e| UpdateError::Network(e.to_string()))?;
            if available == 0 {
                break;
            }
            let to_read = (available as usize).min(buf.len()) as u32;
            let mut read: u32 = 0;
            WinHttpReadData(
                request.0,
                buf.as_mut_ptr().cast(),
                to_read,
                &mut read,
            )
            .map_err(|e| UpdateError::Network(e.to_string()))?;
            if read == 0 {
                break;
            }
            on_chunk(&buf[..read as usize], content_length)?;
        }

        Ok(status_code as u16)
    }
}

#[cfg(not(windows))]
fn winhttp_get(
    url: &str,
    _accept: &str,
    _expected_len: Option<u64>,
    _on_chunk: impl FnMut(&[u8], u64) -> Result<(), UpdateError>,
) -> Result<u16, UpdateError> {
    let _ = parse_url(url)?;
    Err(UpdateError::UnsupportedPlatform)
}
