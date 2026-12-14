// Rust guideline compliant 2026-02-21
//! Public Google Drive folder photo sync with exponential backoff and persistent deduplication.
//!
//! Works without an API key or OAuth by reading Google Drive's public
//! `embeddedfolderview?id=<FOLDER_ID>#list` HTML listing, filtering strictly to image files,
//! downloading bandwidth-efficient 2560px JPEGs via `lh3.googleusercontent.com/d/<ID>=w2560`
//! (with `uc?export=download` fallback + local resize), and recording imported Drive file IDs
//! in `<config_dir>/gdrive_imported.json` so deleted or previously imported files are never
//! re-imported.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Minimum idle polling interval after new photos are found (15 minutes).
pub const MIN_IDLE_BACKOFF_SECS: u64 = 15 * 60;

/// Maximum idle polling interval when no new photos appear (3 days = 72 hours).
pub const MAX_IDLE_BACKOFF_SECS: u64 = 72 * 3600;

/// Initial error backoff interval (10 minutes).
pub const MIN_ERR_BACKOFF_SECS: u64 = 10 * 60;

/// Maximum error backoff interval (24 hours).
pub const MAX_ERR_BACKOFF_SECS: u64 = 24 * 3600;

/// Maximum new images downloaded in a single sync pass to keep network & CPU usage gentle.
#[cfg(not(target_arch = "wasm32"))]
const MAX_DOWNLOADS_PER_PASS: usize = 40;

/// Maximum edge dimension for locally saved Drive photos (2x display for smooth Ken Burns).
#[cfg(not(target_arch = "wasm32"))]
const GDRIVE_MAX_DIM: u32 = 2560;

/// Browser User-Agent for Google Drive public folder requests.
#[cfg(not(target_arch = "wasm32"))]
const GDRIVE_UA: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36";

/// Per-link status snapshot for a configured Google Drive public folder.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct GDriveLinkStatus {
    /// Original URL or folder ID.
    pub url: String,
    /// Parsed folder title from Google Drive (e.g. `"Gallery_fridberg"`).
    pub folder_name: String,
    /// Total image files seen in this folder on the last check.
    pub total_images_found: usize,
    /// Newly imported images from this folder during the last sync.
    pub last_imported: usize,
    /// Human-readable status summary for this folder.
    pub status_text: String,
    /// Last error message for this folder (empty if healthy).
    pub last_error: String,
}

/// Live status snapshot rendered in Settings -> Drive and the Web Portal.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct GDriveStatus {
    /// Whether a sync or test is currently running.
    pub syncing: bool,
    /// Per-link status snapshots matching `FrameConfig::gdrive_urls`.
    pub links: Vec<GDriveLinkStatus>,
    /// Total image files seen across all folders on the last successful check.
    pub total_images_found: usize,
    /// Number of newly imported images during the last sync across all folders.
    pub last_imported: usize,
    /// Total lifetime imported Google Drive file IDs in the dedup ledger.
    pub total_imported_ever: usize,
    /// Human-readable overall status summary.
    pub status_text: String,
    /// Last error message (empty if all links are healthy).
    pub last_error: String,
    /// Consecutive error count (drives exponential error backoff).
    pub consecutive_errors: u32,
    /// Current scheduled check interval in seconds (exponential backoff up to 3 days).
    pub next_interval_secs: u64,
}

/// Event emitted to the main frame loop when a new photo is imported from Google Drive.
#[derive(Debug, Clone)]
pub enum GDriveEvent {
    /// A newly downloaded & converted image is ready to add to the slideshow queue.
    PhotoImported(PathBuf),
}

/// A single file entry parsed from Google Drive's public `embeddedfolderview` HTML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveEntry {
    pub id: String,
    pub name: String,
    pub mime: String,
}

/// Extracts a Google Drive folder ID from a share URL or bare ID string.
pub fn extract_folder_id(input: &str) -> Option<String> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    // 1. `.../folders/<ID>...`
    if let Some(pos) = s.find("/folders/") {
        let rest = &s[pos + "/folders/".len()..];
        let id: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if id.len() >= 10 {
            return Some(id);
        }
    }
    // 2. `...?id=<ID>` or `&id=<ID>`
    for needle in ["?id=", "&id="] {
        if let Some(pos) = s.find(needle) {
            let rest = &s[pos + needle.len()..];
            let id: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if id.len() >= 10 {
                return Some(id);
            }
        }
    }
    // 3. Bare folder ID (no slashes, spaces, or protocol)
    if s.len() >= 15
        && s.len() <= 96
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Some(s.to_owned());
    }
    None
}

/// Computes the next idle backoff interval (seconds): doubles (`x2`) each empty check up to 3 days.
pub fn next_idle_backoff_secs(empty_checks: u32) -> u64 {
    let shift = empty_checks.min(10);
    MIN_IDLE_BACKOFF_SECS
        .saturating_mul(1u64 << shift)
        .min(MAX_IDLE_BACKOFF_SECS)
}

/// Computes the next error backoff interval (seconds): doubles (`x2`) each failure up to 24 hours.
pub fn next_error_backoff_secs(consecutive_errors: u32) -> u64 {
    let shift = consecutive_errors.saturating_sub(1).min(10);
    MIN_ERR_BACKOFF_SECS
        .saturating_mul(1u64 << shift)
        .min(MAX_ERR_BACKOFF_SECS)
}

/// Formats a duration in seconds as a compact human-readable label (`15m`, `2h`, `3d`).
pub fn format_interval(secs: u64) -> String {
    if secs >= 86_400 {
        let days = secs as f64 / 86_400.0;
        if (days - days.round()).abs() < 0.05 {
            format!("{}d", days.round() as u64)
        } else {
            format!("{days:.1}d")
        }
    } else if secs >= 3600 {
        let hrs = secs as f64 / 3600.0;
        if (hrs - hrs.round()).abs() < 0.05 {
            format!("{}h", hrs.round() as u64)
        } else {
            format!("{hrs:.1}h")
        }
    } else {
        format!("{}m", (secs / 60).max(1))
    }
}

/// Returns `true` if a Google Drive entry is an image (by MIME type or filename extension).
pub fn is_image_entry(entry: &DriveEntry) -> bool {
    if entry.mime.to_ascii_lowercase().starts_with("image/") {
        return true;
    }
    let ext = Path::new(&entry.name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "jpg"
            | "jpeg"
            | "jpe"
            | "jfif"
            | "png"
            | "webp"
            | "gif"
            | "bmp"
            | "tif"
            | "tiff"
            | "heic"
            | "heif"
            | "hif"
            | "avif"
            | "dng"
            | "arw"
            | "cr2"
            | "nef"
            | "orf"
            | "raf"
            | "rw2"
    )
}

/// Parses folder title and file entries from Google Drive's `embeddedfolderview` HTML.
pub fn parse_embedded_folder_html(html: &str) -> Result<(String, Vec<DriveEntry>), String> {
    if !html.contains("flip-entries") && !html.contains("flip-entry") {
        if html.contains("ServiceLogin") || html.contains("accounts.google.com") {
            return Err("Folder requires sign-in (set Drive sharing to 'Anyone with the link')".to_owned());
        }
        return Err("Could not read folder listing (check link is a public Drive folder)".to_owned());
    }

    let folder_name = extract_between(html, "<title>", "</title>")
        .map(html_unescape)
        .unwrap_or_else(|| "Google Drive Folder".to_owned());

    let mut entries = Vec::new();
    let mut cursor = 0usize;
    let marker = "id=\"entry-";

    while let Some(rel) = html[cursor..].find(marker) {
        let id_start = cursor + rel + marker.len();
        let Some(id_end_rel) = html[id_start..].find('"') else {
            break;
        };
        let id = html[id_start..id_start + id_end_rel].to_owned();
        let chunk_start = id_start + id_end_rel;
        let next_entry = html[chunk_start..]
            .find(marker)
            .map(|p| chunk_start + p)
            .unwrap_or(html.len());
        let chunk = &html[chunk_start..next_entry];

        let mime = extract_between(chunk, "/16/type/", "\"")
            .unwrap_or_default()
            .to_owned();
        let name = extract_between(chunk, "class=\"flip-entry-title\">", "</div>")
            .map(html_unescape)
            .unwrap_or_default();

        if !id.is_empty() && !name.is_empty() {
            entries.push(DriveEntry { id, name, mime });
        }
        cursor = next_entry;
    }

    Ok((folder_name, entries))
}

fn extract_between<'a>(haystack: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let s = haystack.find(start)? + start.len();
    let e = haystack[s..].find(end)?;
    Some(&haystack[s..s + e])
}

fn html_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

// ---------------------------------------------------------------------------
// Native background sync service (Android & Linux)
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::*;
    use image::imageops::FilterType;
    use std::fs;
    use std::io::Read;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    struct SharedConfig {
        urls: Vec<String>,
        photo_dir: String,
        config_dir: PathBuf,
        trigger_now: bool,
    }

    /// Background Google Drive public folder synchronization worker.
    pub struct GDriveSync {
        shared: Arc<(Mutex<SharedConfig>, Condvar)>,
        status: Arc<Mutex<GDriveStatus>>,
        rx: Receiver<GDriveEvent>,
    }

    impl GDriveSync {
        /// Starts the background Google Drive sync worker.
        pub fn start(urls: Vec<String>, photo_dir: String, config_dir: PathBuf) -> Self {
            let (tx, rx) = mpsc::channel();
            let imported_count = load_imported_ids(&config_dir).len();
            let has_links = urls.iter().any(|u| !u.trim().is_empty());
            let initial_links: Vec<GDriveLinkStatus> = urls
                .iter()
                .map(|u| GDriveLinkStatus {
                    url: u.clone(),
                    status_text: "Waiting for first check...".to_owned(),
                    ..Default::default()
                })
                .collect();
            let initial_status = GDriveStatus {
                links: initial_links,
                total_imported_ever: imported_count,
                status_text: if has_links {
                    "Waiting for first check...".to_owned()
                } else {
                    "No Google Drive links configured".to_owned()
                },
                next_interval_secs: MIN_IDLE_BACKOFF_SECS,
                ..Default::default()
            };
            let status = Arc::new(Mutex::new(initial_status));
            let shared = Arc::new((
                Mutex::new(SharedConfig {
                    urls,
                    photo_dir,
                    config_dir,
                    trigger_now: has_links,
                }),
                Condvar::new(),
            ));

            let sh_bg = Arc::clone(&shared);
            let st_bg = Arc::clone(&status);
            let _ = std::thread::Builder::new()
                .name("gdrive-sync".to_owned())
                .spawn(move || worker_loop(sh_bg, st_bg, tx));

            Self { shared, status, rx }
        }

        /// Updates the configured Google Drive URLs / photo directory.
        pub fn update(&self, urls: &[String], photo_dir: &str) {
            let (lock, cvar) = &*self.shared;
            if let Ok(mut g) = lock.lock() {
                let changed = g.urls.as_slice() != urls || g.photo_dir != photo_dir;
                g.urls = urls.to_vec();
                g.photo_dir = photo_dir.to_owned();
                if let Ok(mut st) = self.status.lock() {
                    // Keep existing status entries for retained URLs, add stubs for new ones.
                    let mut next_links = Vec::with_capacity(urls.len());
                    for u in urls {
                        if let Some(existing) = st.links.iter().find(|l| l.url == *u) {
                            next_links.push(existing.clone());
                        } else {
                            next_links.push(GDriveLinkStatus {
                                url: u.clone(),
                                status_text: "Queued for sync...".to_owned(),
                                ..Default::default()
                            });
                        }
                    }
                    st.links = next_links;
                    if urls.is_empty() {
                        st.status_text = "No Google Drive links configured".to_owned();
                        st.last_error.clear();
                        st.total_images_found = 0;
                    }
                }
                if changed && !urls.is_empty() {
                    g.trigger_now = true;
                    cvar.notify_all();
                }
            }
        }

        /// Immediately triggers a manual test & sync pass (resets backoff).
        pub fn trigger_now(&self) {
            let (lock, cvar) = &*self.shared;
            if let Ok(mut g) = lock.lock() {
                g.trigger_now = true;
                cvar.notify_all();
            }
        }

        /// Returns a snapshot of the current Google Drive sync status.
        pub fn status(&self) -> GDriveStatus {
            self.status.lock().map(|g| g.clone()).unwrap_or_default()
        }

        /// Polls for any newly imported photo events.
        pub fn try_recv(&self) -> Option<GDriveEvent> {
            self.rx.try_recv().ok()
        }
    }

    fn worker_loop(
        shared: Arc<(Mutex<SharedConfig>, Condvar)>,
        status: Arc<Mutex<GDriveStatus>>,
        tx: Sender<GDriveEvent>,
    ) {
        let mut empty_checks: u32 = 0;
        let mut consecutive_errors: u32 = 0;
        let mut next_wait = Duration::from_secs(MIN_IDLE_BACKOFF_SECS);
        let mut last_run = Instant::now();

        // Give the app a few seconds to boot & connect to Wi-Fi before the initial background sync.
        std::thread::sleep(Duration::from_secs(6));

        loop {
            let (urls, photo_dir, config_dir, manual) = {
                let (lock, cvar) = &*shared;
                let mut g = match lock.lock() {
                    Ok(g) => g,
                    Err(_) => return,
                };
                loop {
                    if g.trigger_now {
                        g.trigger_now = false;
                        break (g.urls.clone(), g.photo_dir.clone(), g.config_dir.clone(), true);
                    }
                    if !g.urls.is_empty() && last_run.elapsed() >= next_wait {
                        break (g.urls.clone(), g.photo_dir.clone(), g.config_dir.clone(), false);
                    }
                    let sleep_for = if g.urls.is_empty() {
                        Duration::from_secs(60)
                    } else {
                        next_wait
                            .saturating_sub(last_run.elapsed())
                            .min(Duration::from_secs(60))
                    };
                    let Ok((guard, _)) = cvar.wait_timeout(g, sleep_for) else {
                        return;
                    };
                    g = guard;
                }
            };

            if manual {
                empty_checks = 0;
                consecutive_errors = 0;
            }

            if urls.is_empty() {
                if let Ok(mut st) = status.lock() {
                    st.syncing = false;
                    st.links.clear();
                    st.status_text = "No Google Drive links configured".to_owned();
                    st.last_error.clear();
                }
                last_run = Instant::now();
                continue;
            }

            if let Ok(mut st) = status.lock() {
                st.syncing = true;
                st.status_text = format!("Checking {} Google Drive folder(s)...", urls.len());
            }

            let mut link_results = Vec::with_capacity(urls.len());
            let mut sum_images = 0usize;
            let mut sum_imported = 0usize;
            let mut total_ever = load_imported_ids(&config_dir).len();
            let mut first_err = String::new();
            let mut ok_count = 0usize;

            for (idx, url) in urls.iter().enumerate() {
                if let Ok(mut st) = status.lock() {
                    st.status_text = format!("Checking folder {}/{}...", idx + 1, urls.len());
                }
                match run_sync_pass(url, &photo_dir, &config_dir, &status, &tx) {
                    Ok((folder_name, total_images, newly_imported, ever)) => {
                        ok_count += 1;
                        sum_images += total_images;
                        sum_imported += newly_imported;
                        total_ever = ever;
                        let msg = if newly_imported > 0 {
                            format!("Imported {newly_imported} new ({total_images} images)")
                        } else {
                            format!("Up to date ({total_images} images)")
                        };
                        link_results.push(GDriveLinkStatus {
                            url: url.clone(),
                            folder_name,
                            total_images_found: total_images,
                            last_imported: newly_imported,
                            status_text: msg,
                            last_error: String::new(),
                        });
                    }
                    Err(err) => {
                        if first_err.is_empty() {
                            first_err = err.clone();
                        }
                        link_results.push(GDriveLinkStatus {
                            url: url.clone(),
                            folder_name: String::new(),
                            total_images_found: 0,
                            last_imported: 0,
                            status_text: format!("Error: {err}"),
                            last_error: err,
                        });
                    }
                }
            }

            if ok_count == 0 && !first_err.is_empty() {
                consecutive_errors = consecutive_errors.saturating_add(1);
                let interval_secs = next_error_backoff_secs(consecutive_errors);
                next_wait = Duration::from_secs(interval_secs);
                let summary = format!(
                    "Error (retry in {}): {first_err}",
                    format_interval(interval_secs)
                );
                log::warn!("Google Drive sync failed (#{consecutive_errors}): {first_err}");
                if let Ok(mut st) = status.lock() {
                    st.syncing = false;
                    st.links = link_results;
                    st.total_images_found = sum_images;
                    st.last_imported = sum_imported;
                    st.total_imported_ever = total_ever;
                    st.last_error = first_err;
                    st.consecutive_errors = consecutive_errors;
                    st.next_interval_secs = interval_secs;
                    st.status_text = summary;
                }
            } else {
                consecutive_errors = 0;
                if sum_imported > 0 {
                    empty_checks = 0;
                } else {
                    empty_checks = empty_checks.saturating_add(1);
                }
                let interval_secs = next_idle_backoff_secs(empty_checks);
                next_wait = Duration::from_secs(interval_secs);
                let summary = if sum_imported > 0 {
                    format!(
                        "Synced {}/{} folder(s): +{sum_imported} new ({sum_images} images, next check in {})",
                        ok_count,
                        urls.len(),
                        format_interval(interval_secs)
                    )
                } else {
                    format!(
                        "Synced {}/{} folder(s): up to date ({sum_images} images, next check in {})",
                        ok_count,
                        urls.len(),
                        format_interval(interval_secs)
                    )
                };
                log::info!("Google Drive sync: {summary}");
                if let Ok(mut st) = status.lock() {
                    st.syncing = false;
                    st.links = link_results;
                    st.total_images_found = sum_images;
                    st.last_imported = sum_imported;
                    st.total_imported_ever = total_ever;
                    st.last_error = first_err;
                    st.consecutive_errors = 0;
                    st.next_interval_secs = interval_secs;
                    st.status_text = summary;
                }
            }

            last_run = Instant::now();
        }
    }

    fn run_sync_pass(
        url: &str,
        photo_dir: &str,
        config_dir: &Path,
        status: &Arc<Mutex<GDriveStatus>>,
        tx: &Sender<GDriveEvent>,
    ) -> Result<(String, usize, usize, usize), String> {
        let folder_id = extract_folder_id(url)
            .ok_or_else(|| "Invalid Google Drive folder link".to_owned())?;

        let list_url = format!("https://drive.google.com/embeddedfolderview?id={folder_id}#list");
        let resp = ureq::get(&list_url)
            .set("User-Agent", GDRIVE_UA)
            .timeout(Duration::from_secs(20))
            .call()
            .map_err(|e| format!("Network/HTTP error: {e}"))?;

        let html = resp
            .into_string()
            .map_err(|e| format!("Read listing failed: {e}"))?;

        let (folder_name, all_entries) = parse_embedded_folder_html(&html)?;
        let images: Vec<DriveEntry> = all_entries.into_iter().filter(is_image_entry).collect();
        let total_images = images.len();

        let mut imported_ids = load_imported_ids(config_dir);
        let pending: Vec<DriveEntry> = images
            .into_iter()
            .filter(|e| !imported_ids.contains(&e.id))
            .collect();

        let to_fetch = pending.len().min(MAX_DOWNLOADS_PER_PASS);
        let mut newly_imported = 0usize;

        for (i, entry) in pending.into_iter().take(to_fetch).enumerate() {
            if let Ok(mut st) = status.lock() {
                st.status_text = format!(
                    "{folder_name}: downloading {}/{} ({})...",
                    i + 1,
                    to_fetch,
                    entry.name
                );
            }

            match download_and_convert_image(&entry, Path::new(photo_dir)) {
                Ok(saved_path) => {
                    imported_ids.insert(entry.id.clone());
                    save_imported_ids(config_dir, &imported_ids);
                    newly_imported += 1;
                    let _ = tx.send(GDriveEvent::PhotoImported(saved_path));
                }
                Err(err) => {
                    log::warn!("Google Drive skip {} ({}): {err}", entry.name, entry.id);
                    // On rate-limit (429/503), abort this pass and trigger exponential backoff.
                    if err.contains("429") || err.contains("503") {
                        return Err(format!("Rate-limited by Google Drive ({err})"));
                    }
                }
            }

            // Gentle pacing between downloads.
            std::thread::sleep(Duration::from_millis(180));
        }

        Ok((folder_name, total_images, newly_imported, imported_ids.len()))
    }

    fn download_and_convert_image(entry: &DriveEntry, photo_dir: &Path) -> Result<PathBuf, String> {
        // 1. Prefer Google's CDN resized endpoint (2560px JPEG, server-side RAW/HEIC conversion!).
        let cdn_url = format!("https://lh3.googleusercontent.com/d/{}=w{}", entry.id, GDRIVE_MAX_DIM);
        let bytes = match fetch_image_bytes(&cdn_url) {
            Ok(b) => b,
            Err(_) => {
                // 2. Fallback to direct Drive download URL.
                let direct_url = format!("https://drive.google.com/uc?export=download&id={}", entry.id);
                fetch_image_bytes(&direct_url)?
            }
        };

        let img = image::load_from_memory(&bytes)
            .map_err(|e| format!("decode image: {e}"))?;

        let resized = if img.width() > GDRIVE_MAX_DIM || img.height() > GDRIVE_MAX_DIM {
            img.resize(GDRIVE_MAX_DIM, GDRIVE_MAX_DIM, FilterType::Triangle)
        } else {
            img
        };

        let _ = fs::create_dir_all(photo_dir);
        let short_id: String = entry.id.chars().take(8).collect();
        let stem_raw = Path::new(&entry.name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("photo");
        let safe_stem: String = stem_raw
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .take(36)
            .collect();
        let out_path = photo_dir.join(format!("gd_{short_id}_{safe_stem}.jpg"));
        resized
            .to_rgb8()
            .save(&out_path)
            .map_err(|e| format!("save JPEG: {e}"))?;

        log::info!("Google Drive imported {} -> {}", entry.name, out_path.display());
        Ok(out_path)
    }

    fn fetch_image_bytes(url: &str) -> Result<Vec<u8>, String> {
        let resp = ureq::get(url)
            .set("User-Agent", GDRIVE_UA)
            .timeout(Duration::from_secs(30))
            .call()
            .map_err(|e| format!("HTTP error: {e}"))?;

        let ct = resp.content_type().to_ascii_lowercase();
        if ct.contains("text/html") {
            return Err("HTML response instead of image".to_owned());
        }
        let mut buf = Vec::with_capacity(256 * 1024);
        // Cap download size at 25 MB per image for safety.
        resp.into_reader()
            .take(25 * 1024 * 1024)
            .read_to_end(&mut buf)
            .map_err(|e| format!("read body: {e}"))?;
        if buf.len() < 128 {
            return Err("empty image payload".to_owned());
        }
        Ok(buf)
    }

    fn ledger_path(config_dir: &Path) -> PathBuf {
        config_dir.join("gdrive_imported.json")
    }

    fn load_imported_ids(config_dir: &Path) -> HashSet<String> {
        let p = ledger_path(config_dir);
        fs::read_to_string(&p)
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
            .map(|v| v.into_iter().collect())
            .unwrap_or_default()
    }

    fn save_imported_ids(config_dir: &Path, ids: &HashSet<String>) {
        let mut sorted: Vec<&String> = ids.iter().collect();
        sorted.sort();
        if let Ok(json) = serde_json::to_string_pretty(&sorted) {
            let _ = fs::write(ledger_path(config_dir), json);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::GDriveSync;

// ---------------------------------------------------------------------------
// Web (wasm32) no-op stub
// ---------------------------------------------------------------------------

#[cfg(target_arch = "wasm32")]
pub struct GDriveSync;

#[cfg(target_arch = "wasm32")]
impl GDriveSync {
    pub fn start(_urls: Vec<String>, _photo_dir: String, _config_dir: PathBuf) -> Self {
        Self
    }
    pub fn update(&self, _urls: &[String], _photo_dir: &str) {}
    pub fn trigger_now(&self) {}
    pub fn status(&self) -> GDriveStatus {
        GDriveStatus {
            status_text: "Available on Android / Linux".to_owned(),
            ..Default::default()
        }
    }
    pub fn try_recv(&self) -> Option<GDriveEvent> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_folder_id_from_various_drive_urls() {
        assert_eq!(
            extract_folder_id(
                "https://drive.google.com/drive/folders/1MGFsyGJ67E3bTN7c-pMhUWy2GfPawL9V?usp=sharing"
            )
            .as_deref(),
            Some("1MGFsyGJ67E3bTN7c-pMhUWy2GfPawL9V")
        );
        assert_eq!(
            extract_folder_id(
                "https://drive.google.com/embeddedfolderview?id=1MGFsyGJ67E3bTN7c-pMhUWy2GfPawL9V#list"
            )
            .as_deref(),
            Some("1MGFsyGJ67E3bTN7c-pMhUWy2GfPawL9V")
        );
        assert_eq!(
            extract_folder_id("1MGFsyGJ67E3bTN7c-pMhUWy2GfPawL9V").as_deref(),
            Some("1MGFsyGJ67E3bTN7c-pMhUWy2GfPawL9V")
        );
        assert_eq!(extract_folder_id("not a url"), None);
    }

    #[test]
    fn parses_embedded_folder_html_and_filters_images_only() {
        let sample = r#"<!DOCTYPE html><html><head><title>Gallery_fridberg</title></head>
        <body><div class="flip-entries">
          <div class="flip-entry" id="entry-1VdEEafGrqHkSJW6v39Nak0VqEryTr0kd">
            <img src="https://drive-thirdparty.googleusercontent.com/16/type/image/jpeg"/>
            <div class="flip-entry-title">MAX09659.JPG</div>
          </div>
          <div class="flip-entry" id="entry-16XYiWPDg5BOJPzc4X45uztEh88Re6MLB">
            <img src="https://drive-thirdparty.googleusercontent.com/16/type/image/x-sony-arw"/>
            <div class="flip-entry-title">MAX09658.ARW</div>
          </div>
          <div class="flip-entry" id="entry-99999999999999999999999999999999">
            <img src="https://drive-thirdparty.googleusercontent.com/16/type/application/pdf"/>
            <div class="flip-entry-title">Notes.pdf</div>
          </div>
        </div></body></html>"#;

        let (title, entries) = parse_embedded_folder_html(sample).expect("parse html");
        assert_eq!(title, "Gallery_fridberg");
        assert_eq!(entries.len(), 3);
        let imgs: Vec<&DriveEntry> = entries.iter().filter(|e| is_image_entry(e)).collect();
        assert_eq!(imgs.len(), 2);
        assert_eq!(imgs[0].name, "MAX09659.JPG");
        assert_eq!(imgs[1].name, "MAX09658.ARW");
    }

    #[test]
    fn exponential_backoff_doubles_and_caps_at_3_days() {
        assert_eq!(next_idle_backoff_secs(0), 900); // 15m
        assert_eq!(next_idle_backoff_secs(1), 1800); // 30m
        assert_eq!(next_idle_backoff_secs(2), 3600); // 1h
        assert_eq!(next_idle_backoff_secs(9), MAX_IDLE_BACKOFF_SECS); // 72h cap
        assert_eq!(next_error_backoff_secs(1), 600); // 10m
        assert_eq!(next_error_backoff_secs(2), 1200); // 20m
        assert_eq!(next_error_backoff_secs(10), MAX_ERR_BACKOFF_SECS); // 24h cap
        assert_eq!(format_interval(900), "15m");
        assert_eq!(format_interval(7200), "2h");
        assert_eq!(format_interval(259_200), "3d");
    }
}
