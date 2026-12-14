// Rust guideline compliant 2026-02-21
//! Motion Photo (Samsung & Google Pixel) MP4 extraction and lightweight
//! background H.264 playback into OpenGL slide textures.

use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::fs;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};

/// Decoded RGBA frame ready for fast GL texture upload (`glTexSubImage2D` / `glTexImage2D`).
#[derive(Debug)]
pub struct MotionFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Scans raw photo bytes for an embedded Motion Photo MP4 trailer.
///
/// Supports:
/// - **Samsung Motion Photos**: `MotionPhoto_Data` marker followed directly by an MP4 `ftyp` box.
/// - **Google Pixel / Android XMP Motion Photos**: ISO BMFF `ftyp` box appended after JPEG EOI (`FF D9`).
pub fn extract_motion_photo_mp4(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.len() < 32 {
        return None;
    }

    // 1. Samsung Motion Photos: ASCII marker "MotionPhoto_Data" directly precedes the MP4.
    const SAMSUNG_MARKER: &[u8] = b"MotionPhoto_Data";
    if let Some(pos) = find_subslice(bytes, SAMSUNG_MARKER) {
        let mp4_start = pos + SAMSUNG_MARKER.len();
        if is_valid_mp4_header(&bytes[mp4_start..]) {
            return Some(&bytes[mp4_start..]);
        }
    }

    // 2. Pixel / Android standard Motion Photos: MP4 `ftyp` box appended after JPEG EOI.
    // Scan for `ftyp` with a valid 4-byte big-endian box size immediately preceding it.
    let mut search_from = 2usize; // skip SOI
    while let Some(rel) = find_subslice(&bytes[search_from..], b"ftyp") {
        let ftyp_pos = search_from + rel;
        if ftyp_pos >= 4 {
            let box_start = ftyp_pos - 4;
            if is_valid_mp4_header(&bytes[box_start..]) {
                return Some(&bytes[box_start..]);
            }
        }
        search_from = ftyp_pos + 4;
        if search_from >= bytes.len() {
            break;
        }
    }

    None
}

/// Checks whether `slice` begins with a plausible ISO BMFF `ftyp` box header.
fn is_valid_mp4_header(slice: &[u8]) -> bool {
    if slice.len() < 16 {
        return false;
    }
    let box_size = u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]) as usize;
    if !(16..=128).contains(&box_size) || box_size > slice.len() {
        return false;
    }
    if &slice[4..8] != b"ftyp" {
        return false;
    }
    matches!(
        &slice[8..12],
        b"mp42" | b"mp41" | b"isom" | b"iso2" | b"M4V " | b"qt  " | b"avc1"
    )
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Returns the companion `.mp4` path corresponding to `photo_path` (e.g. `foo_qs.jpg` -> `foo_qs.mp4`).
pub fn companion_mp4_path(photo_path: &Path) -> PathBuf {
    photo_path.with_extension("mp4")
}

/// Returns `Some(mp4_path)` if a non-empty companion Motion Photo `.mp4` exists next to `photo_path`.
#[cfg(not(target_arch = "wasm32"))]
pub fn companion_mp4_for_photo(photo_path: &Path) -> Option<PathBuf> {
    let mp4 = companion_mp4_path(photo_path);
    if fs::metadata(&mp4).is_ok_and(|m| m.is_file() && m.len() >= 1024) {
        Some(mp4)
    } else {
        None
    }
}

/// Extracts an embedded Motion Photo MP4 from `src_path` (if present) and writes it
/// alongside `dst_photo_path` as `<stem>.mp4`.
#[cfg(not(target_arch = "wasm32"))]
pub fn extract_and_save_companion_mp4(src_path: &Path, dst_photo_path: &Path) -> Option<PathBuf> {
    let bytes = fs::read(src_path).ok()?;
    let mp4_bytes = extract_motion_photo_mp4(&bytes)?;
    let out_mp4 = companion_mp4_path(dst_photo_path);
    if fs::write(&out_mp4, mp4_bytes).is_ok() {
        log::info!(
            "Extracted Motion Photo clip ({} KB) -> {}",
            mp4_bytes.len() / 1024,
            out_mp4.display()
        );
        Some(out_mp4)
    } else {
        None
    }
}

/// Converts AVCC length-prefixed H.264 NAL units into Annex-B (`00 00 00 01`) byte stream.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn avcc_sample_to_annex_b(sample: &[u8], out: &mut Vec<u8>) {
    out.clear();
    let mut pos = 0usize;
    while pos + 4 <= sample.len() {
        let len = u32::from_be_bytes([
            sample[pos],
            sample[pos + 1],
            sample[pos + 2],
            sample[pos + 3],
        ]) as usize;
        pos += 4;
        if len == 0 || pos + len > sample.len() {
            break;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&sample[pos..pos + len]);
        pos += len;
    }
}

/// Background Motion Photo clip player.
#[cfg(not(target_arch = "wasm32"))]
pub struct MotionPlayer {
    stop_flag: Arc<AtomicBool>,
    playing: Arc<AtomicBool>,
    latest_frame: Arc<Mutex<Option<MotionFrame>>>,
    active_photo: Option<PathBuf>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for MotionPlayer {
    fn default() -> Self {
        Self {
            stop_flag: Arc::new(AtomicBool::new(false)),
            playing: Arc::new(AtomicBool::new(false)),
            latest_frame: Arc::new(Mutex::new(None)),
            active_photo: None,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl MotionPlayer {
    /// Stops any currently playing motion clip and clears queued frames.
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        self.playing.store(false, Ordering::Relaxed);
        self.active_photo = None;
        if let Ok(mut g) = self.latest_frame.lock() {
            *g = None;
        }
    }

    /// Starts playing the companion Motion Photo `.mp4` for `photo_path` (once) if present.
    pub fn start_for_photo(&mut self, photo_path: &Path) {
        if self.active_photo.as_deref() == Some(photo_path) {
            return;
        }
        self.stop();
        self.active_photo = Some(photo_path.to_path_buf());

        let Some(mp4_path) = companion_mp4_for_photo(photo_path) else {
            return;
        };

        let stop = Arc::new(AtomicBool::new(false));
        let playing = Arc::new(AtomicBool::new(true));
        self.stop_flag = Arc::clone(&stop);
        self.playing = Arc::clone(&playing);
        let frame_slot = Arc::clone(&self.latest_frame);

        let _ = std::thread::Builder::new()
            .name("motion-player".to_owned())
            .spawn(move || {
                if let Err(err) = play_mp4_once(&mp4_path, &stop, &frame_slot) {
                    log::warn!("Motion Photo playback failed for {}: {err}", mp4_path.display());
                }
                playing.store(false, Ordering::Relaxed);
            });
    }

    /// Returns `true` while a Motion Photo video clip is actively playing.
    pub fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Relaxed)
    }

    /// Polls for the newest decoded RGBA video frame without blocking.
    pub fn take_frame(&self) -> Option<MotionFrame> {
        self.latest_frame.lock().ok().and_then(|mut g| g.take())
    }
}

/// Decodes and paces the H.264 video track of `mp4_path` once into `frame_slot`.
#[cfg(not(target_arch = "wasm32"))]
fn play_mp4_once(
    mp4_path: &Path,
    stop: &AtomicBool,
    frame_slot: &Mutex<Option<MotionFrame>>,
) -> Result<(), String> {
    use openh264::formats::YUVSource;
    use std::io::BufReader;
    use std::time::{Duration, Instant};

    let file = fs::File::open(mp4_path).map_err(|e| format!("open mp4: {e}"))?;
    let size = file.metadata().map_err(|e| format!("stat mp4: {e}"))?.len();
    let reader = BufReader::new(file);
    let mut mp4 = mp4::Mp4Reader::read_header(reader, size).map_err(|e| format!("mp4 header: {e}"))?;

    let video_track_id = mp4
        .tracks()
        .values()
        .find(|t| matches!(t.media_type(), Ok(mp4::MediaType::H264)))
        .map(|t| t.track_id())
        .ok_or_else(|| "no H.264 track in motion photo mp4".to_owned())?;

    let track = &mp4.tracks()[&video_track_id];
    let timescale = track.timescale().max(1) as f64;
    let sample_count = track.sample_count();
    let sps = track.sequence_parameter_set().ok().map(|b| b.to_vec());
    let pps = track.picture_parameter_set().ok().map(|b| b.to_vec());

    let mut decoder = openh264::decoder::Decoder::new().map_err(|e| format!("openh264 init: {e:?}"))?;

    // Feed SPS + PPS first so openh264 initializes stream parameters.
    let mut annex_b = Vec::with_capacity(64 * 1024);
    if let Some(sps_bytes) = sps {
        annex_b.extend_from_slice(&[0, 0, 0, 1]);
        annex_b.extend_from_slice(&sps_bytes);
    }
    if let Some(pps_bytes) = pps {
        annex_b.extend_from_slice(&[0, 0, 0, 1]);
        annex_b.extend_from_slice(&pps_bytes);
    }
    if !annex_b.is_empty() {
        let _ = decoder.decode(&annex_b);
    }

    let t_start = Instant::now();
    for sample_id in 1..=sample_count {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let Ok(Some(sample)) = mp4.read_sample(video_track_id, sample_id) else {
            continue;
        };

        // Pace playback to the sample's presentation timestamp.
        let pts_secs = sample.start_time as f64 / timescale;
        let target_time = Duration::from_secs_f64(pts_secs.max(0.0));
        let elapsed = t_start.elapsed();
        if target_time > elapsed {
            let wait = (target_time - elapsed).min(Duration::from_millis(250));
            std::thread::sleep(wait);
        }
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }

        avcc_sample_to_annex_b(&sample.bytes, &mut annex_b);
        if annex_b.is_empty() {
            continue;
        }
        if let Ok(Some(yuv)) = decoder.decode(&annex_b) {
            let (w, h) = yuv.dimensions();
            if w > 0 && h > 0 {
                let mut rgba = vec![0u8; w * h * 4];
                yuv.write_rgba8(&mut rgba);
                if let Ok(mut g) = frame_slot.lock() {
                    *g = Some(MotionFrame {
                        width: w as u32,
                        height: h as u32,
                        rgba,
                    });
                }
            }
        }
    }

    Ok(())
}

/// Web (wasm32) no-op MotionPlayer stub.
#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub struct MotionPlayer;

#[cfg(target_arch = "wasm32")]
impl MotionPlayer {
    pub fn stop(&mut self) {}
    pub fn start_for_photo(&mut self, _photo_path: &Path) {}
    pub fn is_playing(&self) -> bool {
        false
    }
    pub fn take_frame(&self) -> Option<MotionFrame> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_mp4_header() -> Vec<u8> {
        // Valid 24-byte `ftypmp42` box followed by dummy payload.
        let mut v = Vec::new();
        v.extend_from_slice(&24u32.to_be_bytes());
        v.extend_from_slice(b"ftypmp42");
        v.extend_from_slice(&0u32.to_be_bytes());
        v.extend_from_slice(b"mp42isom");
        v.extend_from_slice(b"mdat_dummy_payload_bytes");
        v
    }

    #[test]
    fn extracts_samsung_motion_photo_mp4() {
        let mp4 = fake_mp4_header();
        let mut blob = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0xFF, 0xD9];
        blob.extend_from_slice(b"MotionPhoto_Data");
        blob.extend_from_slice(&mp4);
        assert_eq!(extract_motion_photo_mp4(&blob), Some(mp4.as_slice()));
    }

    #[test]
    fn extracts_pixel_motion_photo_mp4() {
        let mp4 = fake_mp4_header();
        let mut blob = vec![0xFF, 0xD8, 0x01, 0x02, 0x03, 0xFF, 0xD9];
        blob.extend_from_slice(&mp4);
        assert_eq!(extract_motion_photo_mp4(&blob), Some(mp4.as_slice()));
    }

    #[test]
    fn plain_jpeg_returns_none() {
        let blob = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0xFF, 0xD9];
        assert_eq!(extract_motion_photo_mp4(&blob), None);
    }

    #[test]
    fn avcc_to_annex_b_converts_multiple_nals() {
        let mut avcc = Vec::new();
        avcc.extend_from_slice(&3u32.to_be_bytes());
        avcc.extend_from_slice(&[0x65, 0xAA, 0xBB]);
        avcc.extend_from_slice(&2u32.to_be_bytes());
        avcc.extend_from_slice(&[0x41, 0xCC]);
        let mut out = Vec::new();
        avcc_sample_to_annex_b(&avcc, &mut out);
        assert_eq!(
            out,
            vec![0, 0, 0, 1, 0x65, 0xAA, 0xBB, 0, 0, 0, 1, 0x41, 0xCC]
        );
    }
}
