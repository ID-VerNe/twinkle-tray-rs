use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo::rerun-if-env-changed=TWINKLE_TRAY_RELEASE_VERSION");

    let version = env::var("TWINKLE_TRAY_RELEASE_VERSION")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.1.0".to_string()));

    println!("cargo::rustc-env=TWINKLE_TRAY_VERSION={version}");

    embed_windows_icon();
}

fn embed_windows_icon() {
    println!("cargo::rerun-if-changed=app.rc");
    println!("cargo::rerun-if-changed=../../assets/app.ico");

    if env::var("CARGO_CFG_TARGET_OS").ok().as_deref() != Some("windows") {
        return;
    }

    let manifest_dir = match env::var("CARGO_MANIFEST_DIR") {
        Ok(d) => PathBuf::from(d),
        Err(_) => return,
    };
    let rc_file = manifest_dir.join("app.rc");
    let ico_file = manifest_dir
        .join("..")
        .join("..")
        .join("assets")
        .join("app.ico");
    if !rc_file.is_file() || !ico_file.is_file() {
        println!("cargo::warning=skipping icon embedding (missing app.rc or ../../assets/app.ico)");
        return;
    }

    let Some(rc_exe) = find_rc_exe() else {
        println!("cargo::warning=rc.exe not found; building without embedded app icon");
        return;
    };

    let out_dir = match env::var("OUT_DIR") {
        Ok(d) => PathBuf::from(d),
        Err(_) => return,
    };
    let res_file = out_dir.join("app.res");

    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status();

    match status {
        Ok(s) if s.success() && res_file.is_file() => {
            println!("cargo::rustc-link-arg-bins={}", res_file.display());
        }
        Ok(s) => {
            println!(
                "cargo::warning=rc.exe exited with status {s}; building without embedded app icon"
            );
        }
        Err(err) => {
            println!(
                "cargo::warning=failed to run {}: {err}; building without embedded app icon",
                rc_exe.display()
            );
        }
    }
}

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let entries = fs::read_dir(kits_bin).ok()?;
    let mut candidates: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path().join("x64").join("rc.exe"))
        .filter(|path| path.is_file())
        .collect();
    candidates.sort();
    candidates.pop()
}
