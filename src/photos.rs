// Rust guideline compliant 2026-02-21

//! Multi-format photo queue with 3-slot (prev/current/next) background decoding and EXIF metadata.

use std::collections::hash_map::DefaultHasher;
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
#[cfg(not(target_arch = "wasm32"))]
use std::thread;
use std::time::UNIX_EPOCH;
use crate::time::Instant;

use anyhow::{Context, Result};
use chrono::{DateTime, Datelike, Utc};
use image::imageops::FilterType;
use image::{DynamicImage, ImageReader};
use rand::seq::SliceRandom;
use rand::thread_rng;

use crate::config::OrderMode;

/// Maximum texture edge length after downscaling to stay within 1 GB device RAM.
const MAX_DECODE_DIM: u32 = 1920;

/// Supported image file extensions (magic bytes are also inspected on decode).
const SUPPORTED_EXTS: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "png", "webp", "gif", "bmp", "tif", "tiff", "tga", "qoi", "ppm",
    "pgm", "pbm", "pnm", "ico", "hdr", "ff", "exr", "dds", "heic", "heif", "hif", "avif", "dng",
    "arw", "cr2", "nef", "orf", "raf", "rw2",
];

/// Calendar date `(year, month, day)` extracted from EXIF, filename, or file mtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhotoDate {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

/// Which slide slot a background decode belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeSlot {
    /// The active center slide.
    Current,
    /// The next slide ready to appear on the right during a left swipe or advance.
    Next,
    /// The previous slide ready to appear on the left during a right swipe or back step.
    Prev,
}

/// Decoded RGBA image and EXIF metadata ready for OpenGL texture upload.
pub struct DecodedPhoto {
    /// Display filename for UI overlay.
    pub name: String,
    /// Pixel width after EXIF rotation and downscaling.
    pub width: u32,
    /// Pixel height after EXIF rotation and downscaling.
    pub height: u32,
    /// Tightly packed RGBA8 pixel bytes.
    pub rgba: Vec<u8>,
    /// Capture date from EXIF `DateTimeOriginal` (with filename/mtime fallback).
    pub taken_date: Option<PhotoDate>,
    /// Optional camera model from EXIF `Model`.
    pub camera_model: Option<String>,
}

/// Request sent to the background image decoder thread.
struct DecodeRequest {
    /// Generation tag to discard stale results after rescan or index change.
    generation: u64,
    /// Target slide slot.
    slot: DecodeSlot,
    /// Path of the photo to decode.
    path: PathBuf,
}

/// Result returned from the background image decoder thread.
pub struct DecodeResponse {
    /// Generation tag matching the originating request.
    pub generation: u64,
    /// Target slide slot.
    pub slot: DecodeSlot,
    /// Decoded image or error string.
    pub result: Result<DecodedPhoto, String>,
}

// In-browser photo library (wasm32 only): filename -> raw image bytes.
//
// Seeded at startup from IndexedDB (see `web_main::spawn_seed_task`),
// extended by the file picker / drag-and-drop path, and mirrored back to
// IndexedDB so photos survive a page reload.
#[cfg(target_arch = "wasm32")]
thread_local! {
    pub static WEB_STORE: std::cell::RefCell<std::collections::BTreeMap<String, Vec<u8>>> =
        const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}

/// Inserts (or replaces) raw photo bytes under `name` in the web store.
#[cfg(target_arch = "wasm32")]
pub fn web_store_insert(name: &str, bytes: Vec<u8>) {
    WEB_STORE.with(|s| {
        s.borrow_mut().insert(name.to_owned(), bytes);
    });
}

/// Removes `name` from the web store and deletes its IndexedDB record so the
/// photo stays gone after a reload.
#[cfg(target_arch = "wasm32")]
pub fn web_store_remove(name: &str) {
    WEB_STORE.with(|s| {
        s.borrow_mut().remove(name);
    });
    let name = name.to_owned();
    wasm_bindgen_futures::spawn_local(async move {
        if let Err(e) = crate::web_photos::delete(&name).await {
            crate::alog(&format!("IndexedDB delete failed for {name}: {e:?}"));
        }
    });
}

/// Manages photo discovery, exact `current_idx`, and 3-slot asynchronous decoding.
pub struct PhotoQueue {
    /// Ordered list of discovered photo paths.
    paths: Vec<PathBuf>,
    /// Exact index of the currently displayed photo in `paths`.
    current_idx: usize,
    /// Current playback order.
    order: OrderMode,
    /// Monotonic generation counter to invalidate stale decode jobs.
    generation: u64,
    /// Shared latest generation so the worker thread skips stale requests immediately.
    latest_gen: Arc<AtomicU64>,
    /// Channel to send decode jobs to the worker thread.
    tx: Sender<DecodeRequest>,
    /// Channel to receive completed decodes from the worker thread.
    rx: Receiver<DecodeResponse>,
    /// Which slot (if any) is currently decoding on the worker thread.
    in_flight: Option<DecodeSlot>,
    /// wasm32 only: inline-decoded result awaiting `try_recv` (no worker thread).
    #[cfg(target_arch = "wasm32")]
    web_resp: Option<DecodeResponse>,
}

impl PhotoQueue {
    /// Spawns the background decoder thread and performs an initial folder scan.
    pub fn new(photo_dir: &str, cache_dir: &Path, order: OrderMode, hidden: &[String]) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<DecodeRequest>();
        let (res_tx, res_rx) = mpsc::channel::<DecodeResponse>();
        let latest_gen = Arc::new(AtomicU64::new(1));
        let worker_gen = Arc::clone(&latest_gen);
        let thumb_dir = cache_dir.join("thumb_cache");
        let _ = fs::create_dir_all(&thumb_dir);

        #[cfg(not(target_arch = "wasm32"))]
        thread::Builder::new()
            .name("photo-decoder".to_owned())
            .spawn(move || decoder_loop(req_rx, res_tx, worker_gen, thumb_dir))
            .expect("failed to spawn photo decoder thread");
        #[cfg(target_arch = "wasm32")]
        {
            // No threads on web: drop the channels; photos arrive via IndexedDB
            // (step 4c) and decode inline on the main thread.
            drop((req_rx, res_tx, worker_gen, thumb_dir));
        }

        let mut queue = Self {
            paths: Vec::new(),
            current_idx: 0,
            order,
            generation: 1,
            latest_gen,
            tx: req_tx,
            rx: res_rx,
            in_flight: None,
            #[cfg(target_arch = "wasm32")]
            web_resp: None,
        };
        queue.rescan(photo_dir, order, hidden);
        queue
    }

    /// Bumps the generation counter so any stale queued decode is skipped immediately.
    fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.latest_gen.store(self.generation, Ordering::Relaxed);
        self.in_flight = None;
    }

    /// Recursively rescans `photo_dir` for supported images, excluding `hidden` filenames.
    pub fn rescan(&mut self, photo_dir: &str, order: OrderMode, hidden: &[String]) {
        self.order = order;
        self.bump_generation();
        self.paths.clear();
        self.current_idx = 0;

        let root = Path::new(photo_dir);
        #[cfg(target_arch = "wasm32")]
        {
            // No filesystem in the browser: the queue mirrors the IndexedDB-
            // backed web store (seeded by index.html before `start()`).
            let names: Vec<String> = WEB_STORE.with(|s| s.borrow().keys().cloned().collect());
            self.paths = names.into_iter().map(PathBuf::from).collect();
        }
        collect_images(root, &mut self.paths);
        if !hidden.is_empty() {
            self.paths.retain(|p| {
                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                !hidden.iter().any(|h| h == name)
            });
        }
        self.paths.sort();
        if matches!(order, OrderMode::Shuffle) {
            self.paths.shuffle(&mut thread_rng());
        }
        log::info!(
            "PhotoQueue scanned {} -> {} photos ({} hidden)",
            photo_dir,
            self.paths.len(),
            hidden.len()
        );
    }

    /// Inserts a newly uploaded photo at `current_idx` so it displays immediately.
    pub fn insert_and_select(&mut self, path: PathBuf) {
        self.bump_generation();
        if let Some(pos) = self.paths.iter().position(|p| p == &path) {
            self.current_idx = pos;
        } else {
            let idx = self.current_idx.min(self.paths.len());
            self.paths.insert(idx, path);
            self.current_idx = idx;
        }
    }

    /// Quietly appends a background-synced photo (e.g. from Google Drive) if not already queued.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn append_if_new(&mut self, path: PathBuf) {
        if !self.paths.iter().any(|p| p == &path) {
            self.paths.push(path);
        }
    }

    /// Permanently deletes a photo by filename from disk and removes it from the queue.
    pub fn delete_by_name(&mut self, name: &str) -> bool {
        self.bump_generation();
        let mut deleted = false;
        let mut target: Option<PathBuf> = None;
        for p in &self.paths {
            if p.file_name().and_then(|s| s.to_str()) == Some(name) {
                target = Some(p.clone());
                break;
            }
        }
        if let Some(path) = target {
            #[cfg(not(target_arch = "wasm32"))]
            if fs::remove_file(&path).is_ok() {
                let _ = fs::remove_file(crate::motion_photo::companion_mp4_path(&path));
                deleted = true;
            }
            #[cfg(target_arch = "wasm32")]
            {
                // Bytes live in IndexedDB; delete its record. `path` is only
                // meaningful as the filename key on web.
                let _ = path;
                web_store_remove(name);
                deleted = true;
            }
        }
        self.paths
            .retain(|p| p.file_name().and_then(|s| s.to_str()) != Some(name));
        if !self.paths.is_empty() {
            self.current_idx %= self.paths.len();
        } else {
            self.current_idx = 0;
        }
        deleted
    }

    /// Removes a hidden filename from the active queue without a full disk rescan.
    pub fn remove_by_name(&mut self, name: &str) {
        self.bump_generation();
        self.paths
            .retain(|p| p.file_name().and_then(|s| s.to_str()) != Some(name));
        if !self.paths.is_empty() {
            self.current_idx %= self.paths.len();
        } else {
            self.current_idx = 0;
        }
    }

    /// Returns the total number of queued photos.
    pub fn len(&self) -> usize {
        self.paths.len()
    }

    /// Returns the path of the currently selected photo, if any.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn current_path(&self) -> Option<&Path> {
        self.paths.get(self.current_idx).map(PathBuf::as_path)
    }

    /// Index of the currently selected photo in `paths` (diagnostics/tests).
    #[cfg(target_arch = "wasm32")]
    pub fn current_idx(&self) -> usize {
        self.current_idx
    }

    /// Returns whether no photos were found.
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    /// Returns whether a background decode is currently in progress.
    pub fn is_decoding(&self) -> bool {
        self.in_flight.is_some()
    }

    /// Advances `current_idx` forward by one (wrapping around) and invalidates in-flight decodes.
    pub fn advance_index(&mut self) {
        if self.paths.is_empty() {
            return;
        }
        self.current_idx = (self.current_idx + 1) % self.paths.len();
        self.bump_generation();
    }

    /// Moves `current_idx` backward by one (wrapping around) and invalidates in-flight decodes.
    pub fn retreat_index(&mut self) {
        if self.paths.is_empty() {
            return;
        }
        let len = self.paths.len();
        self.current_idx = (self.current_idx + len - 1) % len;
        self.bump_generation();
    }

    /// Requests decoding for the specified slide slot if no decode is currently in flight.
    pub fn request_slot(&mut self, slot: DecodeSlot) {
        if self.in_flight.is_some() || self.paths.is_empty() {
            return;
        }
        let len = self.paths.len();
        let idx = match slot {
            DecodeSlot::Current => self.current_idx % len,
            DecodeSlot::Next => (self.current_idx + 1) % len,
            DecodeSlot::Prev => (self.current_idx + len - 1) % len,
        };
        let path = self.paths[idx].clone();
        #[cfg(target_arch = "wasm32")]
        {
            // No worker thread on web: decode inline from the IndexedDB-backed
            // store and deliver through the same try_recv interface.
            self.in_flight = Some(slot);
            let generation = self.generation;
            let result = decode_web_bytes(&path).map_err(|e| format!("{e:#}"));
            self.web_resp = Some(DecodeResponse {
                generation,
                slot,
                result,
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.in_flight = Some(slot);
            let _ = self.tx.send(DecodeRequest {
                generation: self.generation,
                slot,
                path,
            });
        }
    }

    /// Polls for a completed background decode without blocking.
    pub fn try_recv(&mut self) -> Option<(DecodeSlot, Result<DecodedPhoto, String>)> {
        #[cfg(target_arch = "wasm32")]
        if let Some(resp) = self.web_resp.take() {
            if resp.generation != self.generation {
                return None;
            }
            self.in_flight = None;
            return Some((resp.slot, resp.result));
        }
        #[cfg(not(target_arch = "wasm32"))]
        while let Ok(resp) = self.rx.try_recv() {
            if resp.generation != self.generation {
                continue;
            }
            self.in_flight = None;
            return Some((resp.slot, resp.result));
        }
        None
    }
}

/// Background worker loop that decodes images one at a time, skipping stale generations.
fn decoder_loop(
    rx: Receiver<DecodeRequest>,
    tx: Sender<DecodeResponse>,
    latest_gen: Arc<AtomicU64>,
    thumb_dir: PathBuf,
) {
    while let Ok(req) = rx.recv() {
        if req.generation != latest_gen.load(Ordering::Relaxed) {
            continue;
        }
        let result = decode_and_prepare(&req.path, &thumb_dir).map_err(|e| format!("{e:#}"));
        if tx
            .send(DecodeResponse {
                generation: req.generation,
                slot: req.slot,
                result,
            })
            .is_err()
        {
            break;
        }
    }
}

/// Recursively collects candidate image paths, skipping hidden files/dirs.
fn collect_images(dir: &Path, out: &mut Vec<PathBuf>) {
    #[cfg(target_arch = "wasm32")]
    {
        // No filesystem in the browser; photos live in the web store.
        let _ = (dir, out);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            if path.is_dir() {
                collect_images(&path, out);
            } else if path.is_file() && is_supported_extension(&path) {
                out.push(path);
            }
        }
    }
}

/// Decodes a browser photo from the IndexedDB-backed web store (wasm32 only):
/// magic-byte format detection, best-effort EXIF orientation/date from memory,
/// and the same 1920px downscale as the native path. No thumbnail cache on web.
#[cfg(target_arch = "wasm32")]
fn decode_web_bytes(path: &Path) -> Result<DecodedPhoto> {
    let t0 = Instant::now();
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("photo")
        .to_owned();
    let bytes = WEB_STORE
        .with(|s| s.borrow().get(&name).cloned())
        .ok_or_else(|| anyhow::anyhow!("web store missing {name}"))?;

    // Best-effort EXIF from the in-memory bytes.
    let (orientation, taken_date) = {
        let mut cursor = std::io::Cursor::new(bytes.clone());
        match exif::Reader::new().read_from_container(&mut cursor) {
            Ok(exif) => {
                let o = exif
                    .get_field(exif::Tag::Orientation, exif::In::PRIMARY)
                    .and_then(|f| f.value.get_uint(0))
                    .unwrap_or(1);
                let d = exif
                    .get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY)
                    .or_else(|| exif.get_field(exif::Tag::DateTimeDigitized, exif::In::PRIMARY))
                    .or_else(|| exif.get_field(exif::Tag::DateTime, exif::In::PRIMARY))
                    .map(|f| f.display_value().to_string());
                (o, d.as_deref().and_then(parse_exif_date_str))
            }
            Err(_) => (1, None),
        }
    };
    let taken_date = taken_date.or_else(|| parse_date_from_filename(&name));

    let mut reader = ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .context("failed to detect web photo format")?;
    reader.no_limits();
    let img = reader.decode().context("failed to decode web photo")?;
    let oriented = apply_exif_orientation(img, orientation);
    let resized = if oriented.width() > MAX_DECODE_DIM || oriented.height() > MAX_DECODE_DIM {
        oriented.resize(MAX_DECODE_DIM, MAX_DECODE_DIM, FilterType::Triangle)
    } else {
        oriented
    };

    let rgba_img = resized.to_rgba8();
    let (width, height) = rgba_img.dimensions();
    log::info!(
        "Decoded web photo {name} ({width}x{height}) in {:.2}s",
        t0.elapsed().as_secs_f32()
    );

    Ok(DecodedPhoto {
        name,
        width,
        height,
        rgba: rgba_img.into_raw(),
        taken_date,
        camera_model: None,
    })
}

/// Checks if a path has a known image extension (case-insensitive).
fn is_supported_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| {
            let lower = e.to_ascii_lowercase();
            SUPPORTED_EXTS.contains(&lower.as_str())
        })
        .unwrap_or(false)
}

/// Computes a deterministic cache path for a source photo's 1920px pre-oriented thumbnail.
fn thumb_cache_path(thumb_dir: &Path, path: &Path) -> Option<PathBuf> {
    let meta = fs::metadata(path).ok()?;
    let mtime_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    meta.len().hash(&mut hasher);
    mtime_secs.hash(&mut hasher);
    let key = hasher.finish();
    Some(thumb_dir.join(format!("{key:016x}.jpg")))
}

/// Decodes any supported image format (using a 1920px disk cache when available),
/// reads EXIF metadata, applies orientation, and downscales to screen resolution.
fn decode_and_prepare(path: &Path, thumb_dir: &Path) -> Result<DecodedPhoto> {
    let t0 = Instant::now();
    let (orientation, exif_date, camera_model) = read_exif_metadata(path);
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("photo")
        .to_owned();
    let taken_date = exif_date
        .or_else(|| parse_date_from_filename(&name))
        .or_else(|| read_file_mtime_date(path));

    let cache_path = thumb_cache_path(thumb_dir, path);
    if let Some(ref cp) = cache_path
        && cp.is_file()
            && let Ok(cached_img) = image::open(cp) {
                let rgba_img = cached_img.to_rgba8();
                let (width, height) = rgba_img.dimensions();
                log::info!(
                    "Cache hit {name} ({width}x{height}) in {:.0}ms",
                    t0.elapsed().as_secs_f32() * 1000.0
                );
                return Ok(DecodedPhoto {
                    name,
                    width,
                    height,
                    rgba: rgba_img.into_raw(),
                    taken_date,
                    camera_model,
                });
            }

    let oriented = decode_any_image(path, orientation)?;
    let resized = if oriented.width() > MAX_DECODE_DIM || oriented.height() > MAX_DECODE_DIM {
        // Two-step decimation is much faster on ARMv7 for 24-64 MP camera photos.
        let stage = if oriented.width() > MAX_DECODE_DIM * 2 || oriented.height() > MAX_DECODE_DIM * 2
        {
            oriented.resize(MAX_DECODE_DIM * 2, MAX_DECODE_DIM * 2, FilterType::Nearest)
        } else {
            oriented
        };
        stage.resize(MAX_DECODE_DIM, MAX_DECODE_DIM, FilterType::Triangle)
    } else {
        oriented
    };

    let rgba_img = resized.to_rgba8();
    let (width, height) = rgba_img.dimensions();

    // Persist the 1920px disk thumbnail cache asynchronously so freshly received
    // Quick Share / Web Portal photos display immediately without waiting for JPEG re-encoding.
    if let Some(cp) = cache_path {
        let rgb_for_cache = resized.to_rgb8();
        #[cfg(not(target_arch = "wasm32"))]
        let _ = thread::Builder::new()
            .name("thumb-cache-write".to_owned())
            .spawn(move || {
                let _ = rgb_for_cache.save(cp);
            });
        #[cfg(target_arch = "wasm32")]
        drop((rgb_for_cache, cp));
    }

    log::info!(
        "Decoded {name} ({width}x{height}) in {:.2}s",
        t0.elapsed().as_secs_f32()
    );

    Ok(DecodedPhoto {
        name,
        width,
        height,
        rgba: rgba_img.into_raw(),
        taken_date,
        camera_model,
    })
}

/// Reads only the EXIF orientation tag (`1..=8`) for an image file.
pub(crate) fn read_exif_orientation(path: &Path) -> u32 {
    read_exif_metadata(path).0
}

/// Decodes any phone or camera image format into an oriented [`DynamicImage`]:
/// JPEG/JFIF, PNG, WebP, GIF, BMP, TIFF, HEIC/HEIF/HIF (`heic-rs`), AVIF (`oxideav-avif`),
/// DNG/RAW (embedded JPEG preview), and all other `image`-crate formats.
pub(crate) fn decode_any_image(path: &Path, orientation: u32) -> Result<DynamicImage> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();

    // 1. HEIC / HEIF (Samsung Galaxy / iPhone default)
    if matches!(ext.as_str(), "heic" | "heif" | "hif") {
        let bytes =
            fs::read(path).with_context(|| format!("failed to read HEIC {}", path.display()))?;
        return decode_heic_bytes(&bytes, path);
    }

    // 2. AVIF (Android 12+ / Pixel / Chrome / WhatsApp)
    if ext == "avif" {
        let bytes =
            fs::read(path).with_context(|| format!("failed to read AVIF {}", path.display()))?;
        return decode_avif_bytes(&bytes, path);
    }

    // 3. Camera RAW / DNG (Samsung Expert RAW, Pixel RAW, iPhone ProRAW, DSLR RAW)
    if matches!(ext.as_str(), "dng" | "arw" | "cr2" | "nef" | "orf" | "raf" | "rw2") {
        let bytes =
            fs::read(path).with_context(|| format!("failed to read RAW {}", path.display()))?;
        if let Some(jpeg_slice) = extract_largest_embedded_jpeg(&bytes)
            && let Ok(img) = image::load_from_memory_with_format(jpeg_slice, image::ImageFormat::Jpeg) {
                return Ok(apply_exif_orientation(img, orientation));
            }
        // Fallback to TIFF decoder (DNG is TIFF-based).
        if let Ok(img) = image::load_from_memory(&bytes) {
            return Ok(apply_exif_orientation(img, orientation));
        }
        anyhow::bail!("could not extract preview or decode RAW {}", path.display());
    }

    // 4. Standard formats (JPEG, JFIF, PNG, WebP, GIF, BMP, TIFF, ICO, etc.) with magic-byte detection
    let mut reader = ImageReader::open(path)
        .with_context(|| format!("failed to open {}", path.display()))?
        .with_guessed_format()
        .with_context(|| format!("failed to detect format for {}", path.display()))?;
    reader.no_limits();
    match reader.decode() {
        Ok(img) => Ok(apply_exif_orientation(img, orientation)),
        Err(first_err) => {
            // Magic-byte fallback if a phone saved HEIC or AVIF with a .jpg or missing extension.
            if let Ok(bytes) = fs::read(path) {
                if oxideav_avif::probe(&bytes) {
                    return decode_avif_bytes(&bytes, path);
                }
                if heic_rs::probe(&bytes).is_ok() {
                    return decode_heic_bytes(&bytes, path);
                }
            }
            Err(first_err).with_context(|| format!("failed to decode {}", path.display()))
        }
    }
}

fn decode_heic_bytes(bytes: &[u8], path: &Path) -> Result<DynamicImage> {
    let heic_img = heic_rs::decode(bytes, &heic_rs::DecodeOptions::default())
        .map_err(|e| anyhow::anyhow!("failed to decode HEIC {}: {e}", path.display()))?;
    let rgb = image::RgbImage::from_raw(heic_img.width, heic_img.height, heic_img.data)
        .ok_or_else(|| anyhow::anyhow!("invalid HEIC RGB buffer for {}", path.display()))?;
    // `heic-rs` already applies HEIF irot/imir transforms.
    Ok(DynamicImage::ImageRgb8(rgb))
}

fn decode_avif_bytes(bytes: &[u8], path: &Path) -> Result<DynamicImage> {
    let avif_img = oxideav_avif::decode(bytes)
        .map_err(|e| anyhow::anyhow!("failed to decode AVIF {}: {e:?}", path.display()))?;
    let rgba = avif_img.to_rgba8();
    let img = image::RgbaImage::from_raw(avif_img.width(), avif_img.height(), rgba)
        .ok_or_else(|| anyhow::anyhow!("invalid AVIF RGBA buffer for {}", path.display()))?;
    // `oxideav-avif` already applies HEIF irot/imir transforms.
    Ok(DynamicImage::ImageRgba8(img))
}

/// Scans a camera RAW/DNG container for the largest embedded JPEG preview (`FF D8 FF .. FF D9`).
fn extract_largest_embedded_jpeg(bytes: &[u8]) -> Option<&[u8]> {
    let mut best: Option<&[u8]> = None;
    let mut i = 0usize;
    while i + 4 < bytes.len() {
        if bytes[i] == 0xFF && bytes[i + 1] == 0xD8 && bytes[i + 2] == 0xFF {
            // Find matching EOI (FF D9) after at least 4 KB (skip tiny EXIF thumbnails).
            let mut j = i + 4;
            while j + 1 < bytes.len() {
                if bytes[j] == 0xFF && bytes[j + 1] == 0xD9 {
                    let candidate = &bytes[i..=j + 1];
                    if candidate.len() >= 16_384
                        && best.is_none_or(|b| candidate.len() > b.len())
                    {
                        best = Some(candidate);
                    }
                    i = j + 2;
                    break;
                }
                j += 1;
            }
            if j + 1 >= bytes.len() {
                break;
            }
        } else {
            i += 1;
        }
    }
    best
}

/// Reads EXIF orientation, capture date (`DateTimeOriginal`), and camera `Model` in one pass.
fn read_exif_metadata(path: &Path) -> (u32, Option<PhotoDate>, Option<String>) {
    let Ok(file) = File::open(path) else {
        return (1, None, None);
    };
    let mut reader = BufReader::new(file);
    let Ok(exif) = exif::Reader::new().read_from_container(&mut reader) else {
        return (1, None, None);
    };

    let orientation = exif
        .get_field(exif::Tag::Orientation, exif::In::PRIMARY)
        .and_then(|f| f.value.get_uint(0))
        .unwrap_or(1);

    let date_raw = exif
        .get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY)
        .or_else(|| exif.get_field(exif::Tag::DateTimeDigitized, exif::In::PRIMARY))
        .or_else(|| exif.get_field(exif::Tag::DateTime, exif::In::PRIMARY))
        .map(|f| f.display_value().to_string());

    let taken_date = date_raw.as_deref().and_then(parse_exif_date_str);

    let camera_model = exif
        .get_field(exif::Tag::Model, exif::In::PRIMARY)
        .map(|f| {
            f.display_value()
                .to_string()
                .trim_matches('"')
                .trim()
                .to_owned()
        })
        .filter(|s| !s.is_empty());

    (orientation, taken_date, camera_model)
}

/// Parses an EXIF date string like `"2020-09-14 11:43:17"` or `"2020:09:14 11:43:17"`.
fn parse_exif_date_str(raw: &str) -> Option<PhotoDate> {
    let date_part = raw.trim().trim_matches('"').split_whitespace().next()?;
    let mut parts = date_part.split(['-', ':']);
    let year: i32 = parts.next()?.parse().ok()?;
    let month: u32 = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.parse().ok()?;
    if (1970..=2100).contains(&year) && (1..=12).contains(&month) && (1..=31).contains(&day) {
        Some(PhotoDate { year, month, day })
    } else {
        None
    }
}

/// Fallback parser extracting `YYYYMMDD` from camera filenames like `IMG_20200914_114317.jpg`.
fn parse_date_from_filename(name: &str) -> Option<PhotoDate> {
    let bytes = name.as_bytes();
    if bytes.len() < 8 {
        return None;
    }
    for i in 0..=(bytes.len() - 8) {
        if bytes[i..i + 8].iter().all(u8::is_ascii_digit) {
            let s = &name[i..i + 8];
            let year: i32 = s[0..4].parse().ok()?;
            let month: u32 = s[4..6].parse().ok()?;
            let day: u32 = s[6..8].parse().ok()?;
            if (1990..=2099).contains(&year)
                && (1..=12).contains(&month)
                && (1..=31).contains(&day)
            {
                return Some(PhotoDate { year, month, day });
            }
        }
    }
    None
}

/// Last-resort fallback using filesystem modification timestamp.
fn read_file_mtime_date(path: &Path) -> Option<PhotoDate> {
    let mtime = fs::metadata(path).ok()?.modified().ok()?;
    let dt: DateTime<Utc> = mtime.into();
    let year = dt.year();
    if (1990..=2099).contains(&year) {
        Some(PhotoDate {
            year,
            month: dt.month(),
            day: dt.day(),
        })
    } else {
        None
    }
}

/// Applies the EXIF orientation transform to a decoded image.
fn apply_exif_orientation(img: DynamicImage, orientation: u32) -> DynamicImage {
    match orientation {
        2 => img.fliph(),
        3 => img.rotate180(),
        4 => img.flipv(),
        5 => img.rotate90().fliph(),
        6 => img.rotate90(),
        7 => img.rotate270().fliph(),
        8 => img.rotate270(),
        _ => img,
    }
}
