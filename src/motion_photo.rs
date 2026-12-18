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

/// Decodes and paces the video track of `mp4_path` once into `frame_slot`.
///
/// On Android, uses the hardware-accelerated NDK `libmediandk.so` (`AMediaExtractor` +
/// `AMediaCodec`), which supports H.265/HEVC (Samsung Motion HEIC), H.264/AVC (Pixel/Samsung),
/// VP8, and VP9 via the Rockchip VPU. Falls back to `mp4` + `openh264` on non-Android platforms.
#[cfg(not(target_arch = "wasm32"))]
fn play_mp4_once(
    mp4_path: &Path,
    stop: &AtomicBool,
    frame_slot: &Mutex<Option<MotionFrame>>,
) -> Result<(), String> {
    #[cfg(all(target_os = "android", not(feature = "kitkat")))]
    {
        match android_mediacodec::play_mp4_once(mp4_path, stop, frame_slot) {
            Ok(()) => return Ok(()),
            Err(err) => {
                log::warn!(
                    "Android MediaCodec decode failed for {} ({err}); trying openh264 fallback",
                    mp4_path.display()
                );
            }
        }
    }
    #[cfg(feature = "motion-photos")]
    {
        play_mp4_once_openh264(mp4_path, stop, frame_slot)
    }
    #[cfg(not(feature = "motion-photos"))]
    {
        let _ = (mp4_path, stop, frame_slot);
        Err("motion photo video decoding disabled in this build".to_owned())
    }
}

/// Converts a YUV420 frame (NV12 semi-planar when `semi_planar == true`, or I420 planar when `false`)
/// into tightly packed RGBA8 pixels, optionally 2x-downscaling large frames and applying display rotation.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(all(target_os = "android", not(feature = "kitkat"))), allow(dead_code))]
fn yuv420_to_rgba(
    buf: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    slice_height: usize,
    semi_planar: bool,
    rotation_deg: i32,
) -> Option<MotionFrame> {
    if width == 0 || height == 0 || stride < width || slice_height < height {
        return None;
    }
    let y_plane_size = stride.checked_mul(slice_height)?;
    let uv_rows = slice_height.div_ceil(2);
    let uv_stride = stride.div_ceil(2);
    let min_required = if semi_planar {
        y_plane_size + stride * (height.div_ceil(2))
    } else {
        y_plane_size + uv_stride * uv_rows + uv_stride * (height.div_ceil(2))
    };
    if buf.len() < min_required {
        return None;
    }

    // 2x subsample frames wider than 960px for smooth 30fps software YUV->RGBA on RK3326.
    let step = if width > 960 || height > 960 { 2 } else { 1 };
    let sw = (width / step).max(1);
    let sh = (height / step).max(1);
    let rot = ((rotation_deg % 360) + 360) % 360;
    let (out_w, out_h) = if rot == 90 || rot == 270 {
        (sh, sw)
    } else {
        (sw, sh)
    };
    let mut rgba = vec![255u8; out_w * out_h * 4];

    let u_offset = y_plane_size;
    let v_offset = y_plane_size + uv_stride * uv_rows;

    for dy in 0..sh {
        let sy = dy * step;
        let y_row = sy * stride;
        let uv_row_semi = u_offset + (sy / 2) * stride;
        let uv_row_planar = (sy / 2) * uv_stride;

        for dx in 0..sw {
            let sx = dx * step;
            let y_val = buf[y_row + sx] as i32;
            let (u_val, v_val) = if semi_planar {
                let uv_idx = uv_row_semi + (sx & !1);
                (buf[uv_idx] as i32, buf[uv_idx + 1] as i32)
            } else {
                let cx = sx / 2;
                (
                    buf[u_offset + uv_row_planar + cx] as i32,
                    buf[v_offset + uv_row_planar + cx] as i32,
                )
            };

            let c = (y_val - 16).max(0);
            let d = u_val - 128;
            let e = v_val - 128;
            let r = ((298 * c + 409 * e + 128) >> 8).clamp(0, 255) as u8;
            let g = ((298 * c - 100 * d - 208 * e + 128) >> 8).clamp(0, 255) as u8;
            let b = ((298 * c + 516 * d + 128) >> 8).clamp(0, 255) as u8;

            let (ox, oy) = match rot {
                90 => (sh - 1 - dy, dx),
                180 => (sw - 1 - dx, sh - 1 - dy),
                270 => (dy, sw - 1 - dx),
                _ => (dx, dy),
            };
            let dst = (oy * out_w + ox) * 4;
            rgba[dst] = r;
            rgba[dst + 1] = g;
            rgba[dst + 2] = b;
        }
    }

    Some(MotionFrame {
        width: out_w as u32,
        height: out_h as u32,
        rgba,
    })
}

/// Hardware-accelerated Android NDK `libmediandk.so` video decoder (HEVC/H.265, H.264, VP8, VP9).
#[cfg(all(target_os = "android", not(feature = "kitkat")))]
mod android_mediacodec {
    use super::{MotionFrame, yuv420_to_rgba};
    use std::ffi::{CStr, CString, c_char, c_int, c_long, c_void};
    use std::fs::File;
    use std::os::unix::io::AsRawFd;
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    #[repr(C)]
    struct AMediaExtractor {
        _private: [u8; 0],
    }
    #[repr(C)]
    struct AMediaCodec {
        _private: [u8; 0],
    }
    #[repr(C)]
    struct AMediaFormat {
        _private: [u8; 0],
    }

    #[repr(C)]
    #[derive(Default)]
    struct AMediaCodecBufferInfo {
        offset: i32,
        size: i32,
        presentation_time_us: i64,
        flags: u32,
    }

    const AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM: u32 = 4;
    const AMEDIACODEC_INFO_OUTPUT_FORMAT_CHANGED: isize = -2;
    const COLOR_FORMAT_YUV420_PLANAR: i32 = 19;

    #[link(name = "mediandk")]
    unsafe extern "C" {
        fn AMediaExtractor_new() -> *mut AMediaExtractor;
        fn AMediaExtractor_delete(ex: *mut AMediaExtractor) -> c_int;
        fn AMediaExtractor_setDataSourceFd(
            ex: *mut AMediaExtractor,
            fd: c_int,
            offset: i64,
            length: i64,
        ) -> c_int;
        fn AMediaExtractor_getTrackCount(ex: *mut AMediaExtractor) -> usize;
        fn AMediaExtractor_getTrackFormat(
            ex: *mut AMediaExtractor,
            idx: usize,
        ) -> *mut AMediaFormat;
        fn AMediaExtractor_selectTrack(ex: *mut AMediaExtractor, idx: usize) -> c_int;
        fn AMediaExtractor_readSampleData(
            ex: *mut AMediaExtractor,
            buffer: *mut u8,
            capacity: usize,
        ) -> isize;
        fn AMediaExtractor_getSampleTime(ex: *mut AMediaExtractor) -> i64;
        fn AMediaExtractor_advance(ex: *mut AMediaExtractor) -> bool;

        fn AMediaFormat_delete(fmt: *mut AMediaFormat) -> c_int;
        fn AMediaFormat_getInt32(
            fmt: *mut AMediaFormat,
            name: *const c_char,
            out: *mut i32,
        ) -> bool;
        fn AMediaFormat_getString(
            fmt: *mut AMediaFormat,
            name: *const c_char,
            out: *mut *const c_char,
        ) -> bool;

        fn AMediaCodec_createDecoderByType(mime_type: *const c_char) -> *mut AMediaCodec;
        fn AMediaCodec_delete(codec: *mut AMediaCodec) -> c_int;
        fn AMediaCodec_configure(
            codec: *mut AMediaCodec,
            format: *const AMediaFormat,
            surface: *mut c_void,
            crypto: *mut c_void,
            flags: u32,
        ) -> c_int;
        fn AMediaCodec_start(codec: *mut AMediaCodec) -> c_int;
        fn AMediaCodec_stop(codec: *mut AMediaCodec) -> c_int;
        fn AMediaCodec_getInputBuffer(
            codec: *mut AMediaCodec,
            idx: usize,
            out_size: *mut usize,
        ) -> *mut u8;
        fn AMediaCodec_getOutputBuffer(
            codec: *mut AMediaCodec,
            idx: usize,
            out_size: *mut usize,
        ) -> *mut u8;
        fn AMediaCodec_dequeueInputBuffer(codec: *mut AMediaCodec, timeout_us: i64) -> isize;
        fn AMediaCodec_queueInputBuffer(
            codec: *mut AMediaCodec,
            idx: usize,
            offset: c_long,
            size: usize,
            time: u64,
            flags: u32,
        ) -> c_int;
        fn AMediaCodec_dequeueOutputBuffer(
            codec: *mut AMediaCodec,
            info: *mut AMediaCodecBufferInfo,
            timeout_us: i64,
        ) -> isize;
        fn AMediaCodec_getOutputFormat(codec: *mut AMediaCodec) -> *mut AMediaFormat;
        fn AMediaCodec_releaseOutputBuffer(
            codec: *mut AMediaCodec,
            idx: usize,
            render: bool,
        ) -> c_int;
    }

    unsafe fn fmt_i32(fmt: *mut AMediaFormat, key: &[u8]) -> Option<i32> {
        let mut val: i32 = 0;
        let ok = unsafe { AMediaFormat_getInt32(fmt, key.as_ptr().cast::<c_char>(), &mut val) };
        if ok { Some(val) } else { None }
    }

    pub fn play_mp4_once(
        mp4_path: &Path,
        stop: &AtomicBool,
        frame_slot: &Mutex<Option<MotionFrame>>,
    ) -> Result<(), String> {
        let file = File::open(mp4_path).map_err(|e| format!("open mp4: {e}"))?;
        let file_len = file
            .metadata()
            .map_err(|e| format!("stat mp4: {e}"))?
            .len() as i64;

        unsafe {
            let ex = AMediaExtractor_new();
            if ex.is_null() {
                return Err("AMediaExtractor_new failed".to_owned());
            }
            let status = AMediaExtractor_setDataSourceFd(ex, file.as_raw_fd(), 0, file_len);
            if status != 0 {
                AMediaExtractor_delete(ex);
                return Err(format!("setDataSourceFd status={status}"));
            }

            let track_count = AMediaExtractor_getTrackCount(ex);
            let mut video_fmt: *mut AMediaFormat = std::ptr::null_mut();
            let mut mime_owned = String::new();
            let mut rotation_deg: i32 = 0;
            let mut width: usize = 0;
            let mut height: usize = 0;

            for i in 0..track_count {
                let fmt = AMediaExtractor_getTrackFormat(ex, i);
                if fmt.is_null() {
                    continue;
                }
                let mut mime_ptr: *const c_char = std::ptr::null();
                let has_mime = AMediaFormat_getString(fmt, c"mime".as_ptr(), &mut mime_ptr);
                if has_mime && !mime_ptr.is_null() {
                    let mime = CStr::from_ptr(mime_ptr).to_string_lossy();
                    if mime.starts_with("video/") {
                        mime_owned = mime.into_owned();
                        width = fmt_i32(fmt, b"width\0").unwrap_or(0).max(0) as usize;
                        height = fmt_i32(fmt, b"height\0").unwrap_or(0).max(0) as usize;
                        rotation_deg = fmt_i32(fmt, b"rotation-degrees\0").unwrap_or(0);
                        AMediaExtractor_selectTrack(ex, i);
                        video_fmt = fmt;
                        break;
                    }
                }
                AMediaFormat_delete(fmt);
            }

            if video_fmt.is_null() {
                AMediaExtractor_delete(ex);
                return Err("no video track in motion photo mp4".to_owned());
            }

            let mime_c = CString::new(mime_owned.as_str()).map_err(|e| e.to_string())?;
            let codec = AMediaCodec_createDecoderByType(mime_c.as_ptr());
            if codec.is_null() {
                AMediaFormat_delete(video_fmt);
                AMediaExtractor_delete(ex);
                return Err(format!("createDecoderByType({mime_owned}) failed"));
            }

            let cfg_status = AMediaCodec_configure(
                codec,
                video_fmt,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
            );
            AMediaFormat_delete(video_fmt);
            if cfg_status != 0 {
                AMediaCodec_delete(codec);
                AMediaExtractor_delete(ex);
                return Err(format!("AMediaCodec_configure status={cfg_status}"));
            }

            let start_status = AMediaCodec_start(codec);
            if start_status != 0 {
                AMediaCodec_delete(codec);
                AMediaExtractor_delete(ex);
                return Err(format!("AMediaCodec_start status={start_status}"));
            }

            log::info!(
                "Motion Photo MediaCodec started: {mime_owned} {}x{} rot={rotation_deg}",
                width,
                height
            );

            let mut stride = width;
            let mut slice_height = height;
            let mut color_format: i32 = 21; // default NV12 semi-planar
            let mut input_eos = false;
            let mut output_eos = false;
            let mut first_pts_us: Option<i64> = None;
            let mut play_start: Option<Instant> = None;
            let mut idle_iters: u32 = 0;

            while !stop.load(Ordering::Relaxed) && !output_eos {
                if !input_eos {
                    let in_idx = AMediaCodec_dequeueInputBuffer(codec, 5_000);
                    if in_idx >= 0 {
                        let mut cap: usize = 0;
                        let buf_ptr = AMediaCodec_getInputBuffer(codec, in_idx as usize, &mut cap);
                        if !buf_ptr.is_null() && cap > 0 {
                            let sample_size = AMediaExtractor_readSampleData(ex, buf_ptr, cap);
                            if sample_size < 0 {
                                AMediaCodec_queueInputBuffer(
                                    codec,
                                    in_idx as usize,
                                    0,
                                    0,
                                    0,
                                    AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM,
                                );
                                input_eos = true;
                            } else {
                                let pts_us = AMediaExtractor_getSampleTime(ex).max(0) as u64;
                                AMediaCodec_queueInputBuffer(
                                    codec,
                                    in_idx as usize,
                                    0,
                                    sample_size as usize,
                                    pts_us,
                                    0,
                                );
                                AMediaExtractor_advance(ex);
                            }
                        }
                    }
                }

                let mut info = AMediaCodecBufferInfo::default();
                let out_idx = AMediaCodec_dequeueOutputBuffer(codec, &mut info, 5_000);
                if out_idx == AMEDIACODEC_INFO_OUTPUT_FORMAT_CHANGED {
                    let out_fmt = AMediaCodec_getOutputFormat(codec);
                    if !out_fmt.is_null() {
                        if let Some(w) = fmt_i32(out_fmt, b"width\0")
                            && w > 0
                        {
                            width = w as usize;
                        }
                        if let Some(h) = fmt_i32(out_fmt, b"height\0")
                            && h > 0
                        {
                            height = h as usize;
                        }
                        if let Some(s) = fmt_i32(out_fmt, b"stride\0")
                            && s > 0
                        {
                            stride = s as usize;
                        } else {
                            stride = width;
                        }
                        if let Some(sh) = fmt_i32(out_fmt, b"slice-height\0")
                            && sh > 0
                        {
                            slice_height = sh as usize;
                        } else {
                            slice_height = height;
                        }
                        if let Some(cf) = fmt_i32(out_fmt, b"color-format\0") {
                            color_format = cf;
                        }
                        log::info!(
                            "Motion Photo output format: {}x{} stride={} slice_h={} color_fmt={}",
                            width,
                            height,
                            stride,
                            slice_height,
                            color_format
                        );
                        AMediaFormat_delete(out_fmt);
                    }
                } else if out_idx >= 0 {
                    idle_iters = 0;
                    if info.size > 0 {
                        let mut out_cap: usize = 0;
                        let out_ptr =
                            AMediaCodec_getOutputBuffer(codec, out_idx as usize, &mut out_cap);
                        if !out_ptr.is_null() && out_cap > 0 {
                            let start_off = (info.offset.max(0) as usize).min(out_cap);
                            let slice =
                                std::slice::from_raw_parts(out_ptr.add(start_off), out_cap - start_off);
                            let semi_planar = color_format != COLOR_FORMAT_YUV420_PLANAR;
                            if let Some(frame) = yuv420_to_rgba(
                                slice,
                                width,
                                height,
                                stride.max(width),
                                slice_height.max(height),
                                semi_planar,
                                rotation_deg,
                            ) {
                                // Pace playback to presentation timestamps.
                                let base_pts = *first_pts_us.get_or_insert(info.presentation_time_us);
                                let t0 = *play_start.get_or_insert_with(Instant::now);
                                let rel_us = (info.presentation_time_us - base_pts).max(0) as u64;
                                let target = Duration::from_micros(rel_us);
                                let elapsed = t0.elapsed();
                                if target > elapsed {
                                    std::thread::sleep((target - elapsed).min(Duration::from_millis(200)));
                                }
                                if !stop.load(Ordering::Relaxed)
                                    && let Ok(mut g) = frame_slot.lock()
                                {
                                    *g = Some(frame);
                                }
                            }
                        }
                    }
                    AMediaCodec_releaseOutputBuffer(codec, out_idx as usize, false);
                    if (info.flags & AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM) != 0 {
                        output_eos = true;
                    }
                } else if input_eos {
                    idle_iters += 1;
                    if idle_iters > 200 {
                        break;
                    }
                }
            }

            AMediaCodec_stop(codec);
            AMediaCodec_delete(codec);
            AMediaExtractor_delete(ex);
        }

        Ok(())
    }
}

/// Pure-Rust H.264 fallback decoder (used on desktop Linux and as Android fallback).
#[cfg(all(not(target_arch = "wasm32"), feature = "motion-photos"))]
fn play_mp4_once_openh264(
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

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn yuv420_nv12_and_i420_white_and_rotation() {
        // 4x2 neutral white frame (Y=235, U=128, V=128).
        let mut nv12 = vec![235u8; 4 * 2];
        nv12.extend_from_slice(&[128u8; 4]);
        let frame = yuv420_to_rgba(&nv12, 4, 2, 4, 2, true, 0).expect("nv12 frame");
        assert_eq!((frame.width, frame.height), (4, 2));
        assert!(frame.rgba[0] >= 250 && frame.rgba[1] >= 250 && frame.rgba[2] >= 250);
        assert_eq!(frame.rgba[3], 255);

        let rot90 = yuv420_to_rgba(&nv12, 4, 2, 4, 2, true, 90).expect("rot90 frame");
        assert_eq!((rot90.width, rot90.height), (2, 4));

        // 4x2 I420 neutral black frame (Y=16, U=128, V=128).
        let mut i420 = vec![16u8; 4 * 2];
        i420.extend_from_slice(&[128u8; 2]); // U
        i420.extend_from_slice(&[128u8; 2]); // V
        let black = yuv420_to_rgba(&i420, 4, 2, 4, 2, false, 0).expect("i420 frame");
        assert_eq!((black.width, black.height), (4, 2));
        assert_eq!(&black.rgba[0..4], &[0, 0, 0, 255]);
    }
}
