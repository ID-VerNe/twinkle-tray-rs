//! Safe detached Windows self-update PowerShell script generator.

use std::fs;
use std::path::{Path, PathBuf};

use crate::types::UpdateError;

fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Generates the PowerShell script content that waits for `current_pid` to exit,
/// extracts `zip_path`, replaces `exe_name` and `tt-monitor.exe` in `install_dir`,
/// cleans temporary files, and relaunches `exe_name`.
pub fn render_apply_script(
    zip_path: &Path,
    install_dir: &Path,
    exe_name: &str,
    current_pid: u32,
) -> String {
    let zip = ps_quote(&zip_path.to_string_lossy());
    let install = ps_quote(&install_dir.to_string_lossy());
    let exe = ps_quote(exe_name);
    let monitor_exe = ps_quote("tt-monitor.exe");

    format!(
        r#"$ErrorActionPreference = 'Stop'
$ZipPath = {zip}
$InstallDir = {install}
$ExeName = {exe}
$MonitorExe = {monitor_exe}
$TargetPid = {current_pid}

# Wait for the running process to exit so executable locks are released.
try {{
    Wait-Process -Id $TargetPid -Timeout 30 -ErrorAction SilentlyContinue
}} catch {{}}
for ($i = 0; $i -lt 20; $i++) {{
    if (-not (Get-Process -Id $TargetPid -ErrorAction SilentlyContinue)) {{
        break
    }}
    Start-Sleep -Milliseconds 250
}}

$StageDir = Join-Path ([System.IO.Path]::GetTempPath()) ("tt-update-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $StageDir -Force | Out-Null

function Copy-WithRetry {{
    param(
        [string]$Source,
        [string]$Destination
    )
    for ($attempt = 0; $attempt -lt 10; $attempt++) {{
        try {{
            Copy-Item -LiteralPath $Source -Destination $Destination -Force
            return
        }} catch {{
            if ($attempt -eq 9) {{ throw }}
            Start-Sleep -Milliseconds 300
        }}
    }}
}}

try {{
    Expand-Archive -LiteralPath $ZipPath -DestinationPath $StageDir -Force

    foreach ($name in @($ExeName, $MonitorExe)) {{
        $candidate = Get-ChildItem -Path $StageDir -Recurse -File -Filter $name | Select-Object -First 1
        if ($null -ne $candidate) {{
            $dest = Join-Path $InstallDir $name
            Copy-WithRetry -Source $candidate.FullName -Destination $dest
        }}
    }}

    $launchPath = Join-Path $InstallDir $ExeName
    if (Test-Path -LiteralPath $launchPath) {{
        Start-Process -FilePath $launchPath -WorkingDirectory $InstallDir
    }}
}} finally {{
    Remove-Item -LiteralPath $StageDir -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $ZipPath -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue
}}
"#
    )
}

/// Writes the detached PowerShell update script next to `zip_path` (or inside `install_dir`)
/// and returns its path.
pub fn write_apply_script(
    zip_path: &Path,
    install_dir: &Path,
    exe_name: &str,
    current_pid: u32,
) -> Result<PathBuf, UpdateError> {
    let dir = zip_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(install_dir);
    fs::create_dir_all(dir)?;
    let script_path = dir.join("apply-update.ps1");
    let content = render_apply_script(zip_path, install_dir, exe_name, current_pid);
    fs::write(&script_path, content)?;
    Ok(script_path)
}
