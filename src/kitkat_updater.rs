// Rust guideline compliant 2026-02-21

//! Built-in GitHub Releases self-updater for Android 4.4.2 (KitKat / API 19) builds.
//!
//! Android 4.4 cannot run Obtainium (Android 8.0+) and lacks modern system TLS 1.2/1.3 ciphers
//! for `api.github.com`. Because `PictureFrame` bundles `ureq` + `rustls`, KitKat builds can
//! check and install signed `-kitkat.apk` releases (and `SSLauncher` `-armv7.apk` releases)
//! directly over HTTPS using `/system/xbin/su 0 pm install -r`.

#![cfg_attr(not(all(target_os = "android", feature = "kitkat")), allow(dead_code))]

use std::sync::{Mutex, OnceLock};

/// GitHub API endpoint for the latest `PictureFrame` release.
const PF_RELEASES_API: &str =
    "https://api.github.com/repos/maxfridbe/PictureFrame/releases/latest";

/// GitHub API endpoint for the latest `SSLauncher` release.
const SSL_RELEASES_API: &str =
    "https://api.github.com/repos/maxfridbe/SSLauncher/releases/latest";

/// User-Agent header required by the GitHub REST API.
const UPDATER_UA: &str = "PictureFrame-KitKat-Updater/1.0";

/// Delay before the initial automatic background update check after app startup.
const STARTUP_CHECK_DELAY_SECS: u64 = 45;

/// Interval between automatic background update checks (24 hours).
const DAILY_CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;

/// Global updater status string displayed in the KitKat Settings panel.
static STATUS: OnceLock<Mutex<UpdaterState>> = OnceLock::new();

#[derive(Debug, Clone)]
struct UpdaterState {
    busy: bool,
    message: String,
}

fn state_lock() -> &'static Mutex<UpdaterState> {
    STATUS.get_or_init(|| {
        Mutex::new(UpdaterState {
            busy: false,
            message: format!("KitKat auto-updater ready (v{})", crate::APP_VERSION),
        })
    })
}

/// Returns `(is_busy, status_message)` for display in the KitKat Settings panel.
pub fn status_snapshot() -> (bool, String) {
    state_lock()
        .lock()
        .map(|s| (s.busy, s.message.clone()))
        .unwrap_or_else(|_| (false, String::new()))
}

fn set_status(busy: bool, msg: impl Into<String>) {
    if let Ok(mut s) = state_lock().lock() {
        s.busy = busy;
        s.message = msg.into();
    }
}

/// Parses a `yy.mmdd.##` (or optional `v`-prefixed / `-dev`-suffixed) release tag into a
/// comparable `(yy, mmdd, seq, is_release)` tuple.
pub fn parse_version_tuple(raw: &str) -> Option<(u32, u32, u32, bool)> {
    let trimmed = raw.trim().trim_start_matches('v');
    let (core, is_release) = match trimmed.strip_suffix("-dev") {
        Some(c) => (c, false),
        None => (trimmed, true),
    };
    let mut parts = core.split('.');
    let yy = parts.next()?.parse::<u32>().ok()?;
    let mmdd = parts.next()?.parse::<u32>().ok()?;
    let seq = parts.next()?.parse::<u32>().ok()?;
    Some((yy, mmdd, seq, is_release))
}

/// Returns `true` when `remote_tag` is strictly newer than `local_version`.
pub fn is_newer_version(local_version: &str, remote_tag: &str) -> bool {
    match (
        parse_version_tuple(local_version),
        parse_version_tuple(remote_tag),
    ) {
        (Some(l), Some(r)) => r > l,
        _ => false,
    }
}

/// Extracts `(tag_name, download_url)` for the first asset whose filename ends with `suffix`.
pub fn parse_release_asset(json_body: &str, suffix: &str) -> Result<(String, String), String> {
    let val: serde_json::Value =
        serde_json::from_str(json_body).map_err(|e| format!("parse release JSON: {e}"))?;
    let tag = val
        .get("tag_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "missing tag_name".to_owned())?
        .to_owned();
    let assets = val
        .get("assets")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "missing assets array".to_owned())?;
    for asset in assets {
        let name = asset.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if name.ends_with(suffix)
            && let Some(url) = asset.get("browser_download_url").and_then(|v| v.as_str())
        {
            return Ok((tag, url.to_owned()));
        }
    }
    Err(format!("no release asset ending with {suffix} in {tag}"))
}

/// Starts the daily background KitKat updater loop (safe to call once at startup).
#[cfg(all(target_os = "android", feature = "kitkat"))]
pub fn start_background_loop() {
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("kitkat-updater-cron".to_owned())
        .spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(STARTUP_CHECK_DELAY_SECS));
            loop {
                run_check_and_install(true);
                std::thread::sleep(std::time::Duration::from_secs(DAILY_CHECK_INTERVAL_SECS));
            }
        });
}

/// Triggers an immediate background update check & install from the Settings button.
#[cfg(all(target_os = "android", feature = "kitkat"))]
pub fn trigger_manual_check() {
    if let Ok(mut s) = state_lock().lock() {
        if s.busy {
            return;
        }
        s.busy = true;
        s.message = "Checking GitHub Releases...".to_owned();
    }
    let _ = std::thread::Builder::new()
        .name("kitkat-updater-now".to_owned())
        .spawn(|| run_check_and_install(false));
}

#[cfg(all(target_os = "android", feature = "kitkat"))]
fn fetch_text(url: &str) -> Result<String, String> {
    let resp = ureq::get(url)
        .set("User-Agent", UPDATER_UA)
        .set("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(20))
        .call()
        .map_err(|e| format!("HTTP error: {e}"))?;
    resp.into_string().map_err(|e| format!("read body: {e}"))
}

#[cfg(all(target_os = "android", feature = "kitkat"))]
fn download_apk(url: &str, dest_path: &str) -> Result<usize, String> {
    use std::io::Read;
    let resp = ureq::get(url)
        .set("User-Agent", UPDATER_UA)
        .timeout(std::time::Duration::from_secs(120))
        .call()
        .map_err(|e| format!("download failed: {e}"))?;
    let mut bytes = Vec::new();
    resp.into_reader()
        .take(64 * 1024 * 1024)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("read APK failed: {e}"))?;
    // Verify ZIP/APK header magic (`PK\x03\x04`) before attempting installation.
    if bytes.len() < 4 || &bytes[..4] != b"PK\x03\x04" {
        return Err("downloaded file is not a valid APK".to_owned());
    }
    std::fs::write(dest_path, &bytes).map_err(|e| format!("write {dest_path}: {e}"))?;
    Ok(bytes.len())
}

#[cfg(all(target_os = "android", feature = "kitkat"))]
fn installed_package_version(pkg: &str) -> Option<String> {
    let out = std::process::Command::new("/system/xbin/su")
        .args(["0", "dumpsys", "package", pkg])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(ver) = trimmed.strip_prefix("versionName=") {
            return Some(ver.trim().to_owned());
        }
    }
    None
}

#[cfg(all(target_os = "android", feature = "kitkat"))]
fn install_apk_root(apk_path: &str) -> Result<(), String> {
    let out = std::process::Command::new("/system/xbin/su")
        .args(["0", "pm", "install", "-r", apk_path])
        .output()
        .map_err(|e| format!("pm install exec failed: {e}"))?;
    let combined = format!(
        "{} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = std::fs::remove_file(apk_path);
    if combined.contains("Success") {
        Ok(())
    } else {
        Err(format!("pm install failed: {}", combined.trim()))
    }
}

#[cfg(all(target_os = "android", feature = "kitkat"))]
fn run_check_and_install(silent_if_current: bool) {
    set_status(true, "Checking GitHub Releases...");

    // 1. Update SSLauncher first (if installed and a newer release exists).
    let mut ssl_note = String::new();
    if let Some(local_ssl) = installed_package_version("com.vibecoding.frame159klauncher")
        && let Ok(body) = fetch_text(SSL_RELEASES_API)
        && let Ok((tag, url)) = parse_release_asset(&body, "-armv7.apk")
        && is_newer_version(&local_ssl, &tag)
    {
        set_status(true, format!("Downloading SSLauncher {tag}..."));
        let tmp = "/data/local/tmp/sslauncher_update.apk";
        if download_apk(&url, tmp).is_ok() && install_apk_root(tmp).is_ok() {
            ssl_note = format!("Updated SSLauncher -> {tag}. ");
        }
    }

    // 2. Check PictureFrame `-kitkat.apk`.
    let body = match fetch_text(PF_RELEASES_API) {
        Ok(b) => b,
        Err(e) => {
            set_status(false, format!("{ssl_note}Update check failed: {e}"));
            return;
        }
    };
    let (remote_tag, url) = match parse_release_asset(&body, "-kitkat.apk") {
        Ok(pair) => pair,
        Err(e) => {
            set_status(false, format!("{ssl_note}{e}"));
            return;
        }
    };

    if !is_newer_version(crate::APP_VERSION, &remote_tag) {
        let msg = if ssl_note.is_empty() && silent_if_current {
            format!("Up to date (v{})", crate::APP_VERSION)
        } else {
            format!("{ssl_note}PictureFrame up to date (v{})", crate::APP_VERSION)
        };
        set_status(false, msg);
        return;
    }

    set_status(true, format!("Downloading PictureFrame {remote_tag}..."));
    let tmp = "/data/local/tmp/pf_kitkat_update.apk";
    match download_apk(&url, tmp) {
        Ok(n) => {
            set_status(
                true,
                format!(
                    "Installing {remote_tag} ({:.1} MB)...",
                    n as f64 / (1024.0 * 1024.0)
                ),
            );
            // Spawn a detached shell so restarting our own process completes cleanly after `pm install -r`.
            let cmd = format!(
                "pm install -r {tmp} && rm -f {tmp} && am start -n com.vibecoding.frameviewer/android.app.NativeActivity -f 0x10000000"
            );
            match std::process::Command::new("/system/xbin/su")
                .args(["0", "sh", "-c", &cmd])
                .spawn()
            {
                Ok(_) => set_status(true, format!("Installing {remote_tag}, restarting...")),
                Err(e) => set_status(false, format!("Install spawn failed: {e}")),
            }
        }
        Err(e) => set_status(false, format!("Download error: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_release_and_dev_versions_correctly() {
        assert!(is_newer_version("26.1218.01", "26.1218.02"));
        assert!(is_newer_version("26.1218.02-dev", "26.1218.02"));
        assert!(is_newer_version("26.1218.09", "26.1219.01"));
        assert!(!is_newer_version("26.1218.02", "26.1218.02"));
        assert!(!is_newer_version("26.1218.03", "26.1218.02"));
    }

    #[test]
    fn extracts_kitkat_apk_from_github_release_json() {
        let sample = r#"{
            "tag_name": "26.1218.04",
            "assets": [
                {"name": "PictureFrame-26.1218.04-armv7.apk", "browser_download_url": "https://example.invalid/armv7.apk"},
                {"name": "PictureFrame-26.1218.04-kitkat.apk", "browser_download_url": "https://example.invalid/kitkat.apk"}
            ]
        }"#;
        let (tag, url) = parse_release_asset(sample, "-kitkat.apk").unwrap();
        assert_eq!(tag, "26.1218.04");
        assert_eq!(url, "https://example.invalid/kitkat.apk");
    }
}
