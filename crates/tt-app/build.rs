use std::env;

fn main() {
    println!("cargo:rerun-if-env-changed=TWINKLE_TRAY_RELEASE_VERSION");

    let version = env::var("TWINKLE_TRAY_RELEASE_VERSION")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.1.0".to_string()));

    println!("cargo:rustc-env=TWINKLE_TRAY_VERSION={version}");
}
