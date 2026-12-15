// Rust guideline compliant 2026-02-21

//! Ported TechHurts widgets: live NOAA GOES-19 East & JMA Himawari-8/9 satellite imagery,
//! interactive Calculator, circular Countdown Dial, and Wi-Fi TV Remote (Roku ECP / IP Control).

#[cfg(not(target_arch = "wasm32"))]
use std::io::Read;
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::thread;
use std::time::Duration;
use crate::time::Instant;

use anyhow::{Context, Result, bail};
use egui::{Color32, ColorImage, Pos2, RichText, Sense, Stroke, TextureHandle, TextureOptions, Vec2};
use image::imageops::FilterType;

/// NOAA GOES-19 East full-disk GEOCOLOR 1808x1808 JPEG URL (updated every ~10 min).
const GOES_EAST_URL: &str =
    "https://cdn.star.nesdis.noaa.gov/GOES19/ABI/FD/GEOCOLOR/1808x1808.jpg";

/// NOAA GOES-19 East high-res 5424x5424 GEOCOLOR JPEG URL for fullscreen satellite inspection.
const GOES_EAST_HIRES_URL: &str =
    "https://cdn.star.nesdis.noaa.gov/GOES19/ABI/FD/GEOCOLOR/5424x5424.jpg";

/// Max decoded texture edge for fullscreen GOES East inspector (stays safe on 1 GB RAM Mali-G31).
const GOES_HIRES_TEX_DIM: u32 = 2560;

/// CIRA SLIDER Himawari-8/9 latest timestamps JSON URL.
const HIMAWARI_TIMES_URL: &str =
    "https://slider.cira.colostate.edu/data/json/himawari/full_disk/geocolor/latest_times.json";

/// CIRA SLIDER tile host for Himawari-8/9 full-disk imagery.
const HIMAWARI_HOST: &str = "https://slider.cira.colostate.edu";

/// Refresh interval for GOES East and Himawari-8 satellite imagery (10 minutes).
const SAT_REFRESH_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// Display texture dimension in pixels for satellite widget thumbnails.
const SAT_THUMB_DIM: u32 = 300;

/// Decoded satellite frame ready to upload into an `egui::TextureHandle`.
pub struct SatFrame {
    pub image: ColorImage,
    pub updated_label: String,
}

/// Shared background-fetched satellite state for GOES East and Himawari-8.
#[derive(Default)]
struct SatShared {
    goes_pending: Option<SatFrame>,
    goes_error: Option<String>,
    himawari_pending: Option<SatFrame>,
    himawari_error: Option<String>,
    want_goes: bool,
    want_himawari: bool,
}

/// Holds live GPU textures and background fetch state for GOES East & Himawari-8 widgets.
pub struct SatelliteWidgets {
    shared: Arc<Mutex<SatShared>>,
    pub goes_tex: Option<TextureHandle>,
    pub goes_label: String,
    pub goes_error: Option<String>,
    pub himawari_tex: Option<TextureHandle>,
    pub himawari_label: String,
    pub himawari_error: Option<String>,
}

impl SatelliteWidgets {
    /// Spawns the low-priority satellite polling thread (only downloads enabled satellites).
    pub fn start() -> Self {
        let shared = Arc::new(Mutex::new(SatShared::default()));
        let bg = Arc::clone(&shared);
        #[cfg(not(target_arch = "wasm32"))]
        let _ = thread::Builder::new()
            .name("techhurts-sat".to_owned())
            .spawn(move || sat_worker_loop(bg));
        #[cfg(target_arch = "wasm32")]
        wasm_bindgen_futures::spawn_local(async move { sat_worker_loop_web(bg).await });
        Self {
            shared,
            goes_tex: None,
            goes_label: "Loading...".to_owned(),
            goes_error: None,
            himawari_tex: None,
            himawari_label: "Loading...".to_owned(),
            himawari_error: None,
        }
    }

    /// Updates which satellite feeds are enabled and uploads any newly fetched frames to `egui`.
    pub fn sync(&mut self, ctx: &egui::Context, want_goes: bool, want_himawari: bool) {
        if let Ok(mut sh) = self.shared.lock() {
            sh.want_goes = want_goes;
            sh.want_himawari = want_himawari;
            if let Some(frame) = sh.goes_pending.take() {
                self.goes_tex = Some(ctx.load_texture(
                    "goes_east_live",
                    frame.image,
                    TextureOptions::LINEAR,
                ));
                self.goes_label = frame.updated_label;
                self.goes_error = None;
            } else if sh.goes_error.is_some() {
                self.goes_error = sh.goes_error.clone();
            }
            if let Some(frame) = sh.himawari_pending.take() {
                self.himawari_tex = Some(ctx.load_texture(
                    "himawari8_live",
                    frame.image,
                    TextureOptions::LINEAR,
                ));
                self.himawari_label = frame.updated_label;
                self.himawari_error = None;
            } else if sh.himawari_error.is_some() {
                self.himawari_error = sh.himawari_error.clone();
            }
        }
    }
}

/// Polls GOES East and Himawari-8 every 10 minutes whenever enabled.
#[cfg(not(target_arch = "wasm32"))]
fn sat_worker_loop(shared: Arc<Mutex<SatShared>>) {
    // Allow SNTP to fix system clock on boot before opening TLS connections.
    thread::sleep(Duration::from_secs(3));
    let mut last_goes: Option<Instant> = None;
    let mut last_hima: Option<Instant> = None;

    loop {
        let (want_goes, want_hima) = shared
            .lock()
            .map(|s| (s.want_goes, s.want_himawari))
            .unwrap_or((false, false));

        if want_goes && last_goes.is_none_or(|t| t.elapsed() >= SAT_REFRESH_INTERVAL) {
            match fetch_goes_east() {
                Ok(frame) => {
                    log::info!("GOES East satellite frame updated");
                    if let Ok(mut s) = shared.lock() {
                        s.goes_pending = Some(frame);
                        s.goes_error = None;
                    }
                    last_goes = Some(Instant::now());
                }
                Err(e) => {
                    log::warn!("GOES East fetch failed: {e:#}");
                    if let Ok(mut s) = shared.lock() {
                        s.goes_error = Some(format!("{e}"));
                    }
                    last_goes = Some(Instant::now().checked_sub(SAT_REFRESH_INTERVAL).unwrap_or_else(Instant::now) + Duration::from_secs(60));
                }
            }
        }

        if want_hima && last_hima.is_none_or(|t| t.elapsed() >= SAT_REFRESH_INTERVAL) {
            match fetch_himawari8() {
                Ok(frame) => {
                    log::info!("Himawari-8 satellite frame updated");
                    if let Ok(mut s) = shared.lock() {
                        s.himawari_pending = Some(frame);
                        s.himawari_error = None;
                    }
                    last_hima = Some(Instant::now());
                }
                Err(e) => {
                    log::warn!("Himawari-8 fetch failed: {e:#}");
                    if let Ok(mut s) = shared.lock() {
                        s.himawari_error = Some(format!("{e}"));
                    }
                    last_hima = Some(Instant::now().checked_sub(SAT_REFRESH_INTERVAL).unwrap_or_else(Instant::now) + Duration::from_secs(60));
                }
            }
        }

        thread::sleep(Duration::from_secs(2));
    }
}

/// Fetches NOAA GOES-19 East 1808x1808 GEOCOLOR and applies the TechHurts 60% North America crop.
fn fetch_goes_east() -> Result<SatFrame> {
    let bytes = http_get_bytes(GOES_EAST_URL, "TechHurtsGoesEast/1.0")?;
    let img = image::load_from_memory(&bytes).context("decode GOES East JPEG")?;
    // Match TechHurts CropConfig default: top-left 60% x 60% (North America).
    let cw = ((img.width() as f32) * 0.60).round().max(16.0) as u32;
    let ch = ((img.height() as f32) * 0.60).round().max(16.0) as u32;
    let cropped = img.crop_imm(0, 0, cw, ch);
    let resized = cropped
        .resize_exact(SAT_THUMB_DIM, SAT_THUMB_DIM, FilterType::Triangle)
        .to_rgba8();
    let (w, h) = resized.dimensions();
    let color_img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], resized.as_raw());
    Ok(SatFrame {
        image: color_img,
        updated_label: "NOAA GOES-19 • North America".to_owned(),
    })
}

/// Fetches the latest Himawari-8/9 full-disk GEOCOLOR tile from CIRA SLIDER.
fn fetch_himawari8() -> Result<SatFrame> {
    let json_bytes = http_get_bytes(HIMAWARI_TIMES_URL, "TechHurtsHimawari8/1.0")?;
    let json_str = String::from_utf8_lossy(&json_bytes);
    let ts = find_first_14_digits(&json_str).context("no timestamp in Himawari latest_times.json")?;
    let url = format!(
        "{HIMAWARI_HOST}/data/imagery/{}/{}/{}/himawari---full_disk/geocolor/{ts}/00/000_000.png",
        &ts[0..4],
        &ts[4..6],
        &ts[6..8]
    );
    let bytes = http_get_bytes(&url, "TechHurtsHimawari8/1.0")?;
    let img = image::load_from_memory(&bytes).context("decode Himawari-8 PNG")?;
    let resized = img
        .resize_exact(SAT_THUMB_DIM, SAT_THUMB_DIM, FilterType::Triangle)
        .to_rgba8();
    let (w, h) = resized.dimensions();
    let color_img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], resized.as_raw());
    let label = format!("JMA Himawari • {}/{} {}:{}Z", &ts[4..6], &ts[6..8], &ts[8..10], &ts[10..12]);
    Ok(SatFrame {
        image: color_img,
        updated_label: label,
    })
}

/// Finds the first exact 14-digit timestamp (`YYYYMMDDHHMMSS`) in a JSON string.
fn find_first_14_digits(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    let mut run = 0usize;
    for i in 0..bytes.len() {
        if bytes[i].is_ascii_digit() {
            run += 1;
            if run == 14 && !bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                return Some(&s[i + 1 - 14..=i]);
            }
        } else {
            run = 0;
        }
    }
    None
}

/// Downloads a URL into memory with generous timeouts for satellite imagery.
#[cfg(not(target_arch = "wasm32"))]
fn http_get_bytes(url: &str, user_agent: &str) -> Result<Vec<u8>> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(45))
        .user_agent(user_agent)
        .build();
    let resp = agent
        .get(url)
        .call()
        .with_context(|| format!("GET {url}"))?;
    let mut out = Vec::new();
    resp.into_reader()
        .take(12 * 1024 * 1024)
        .read_to_end(&mut out)
        .context("read response body")?;
    if out.is_empty() {
        bail!("empty response from {url}");
    }
    Ok(out)
}

/// Interactive TechHurts Calculator state.
#[derive(Debug, Clone)]
pub struct CalculatorState {
    display: String,
    accumulator: Option<f64>,
    pending_op: Option<char>,
    reset_on_digit: bool,
    pub active: bool,
}

impl Default for CalculatorState {
    fn default() -> Self {
        Self {
            display: "0".to_owned(),
            accumulator: None,
            pending_op: None,
            reset_on_digit: true,
            active: false,
        }
    }
}

impl CalculatorState {
    /// Returns the current display text.
    pub fn text(&self) -> &str {
        &self.display
    }

    /// Handles a calculator button press (`0`..`9`, `.`, `+`, `-`, `*`, `/`, `=`, `C`, `±`).
    pub fn press(&mut self, key: &str) {
        self.active = true;
        match key {
            "C" => {
                *self = Self::default();
            }
            "±" => {
                if let Ok(v) = self.display.parse::<f64>() {
                    self.display = format_calc(-v);
                }
            }
            "+" | "-" | "*" | "/" => {
                let cur = self.display.parse::<f64>().unwrap_or(0.0);
                if let (Some(acc), Some(op)) = (self.accumulator, self.pending_op) {
                    if !self.reset_on_digit {
                        let res = apply_op(acc, cur, op);
                        self.display = format_calc(res);
                        self.accumulator = Some(res);
                    }
                } else {
                    self.accumulator = Some(cur);
                }
                self.pending_op = key.chars().next();
                self.reset_on_digit = true;
            }
            "=" => {
                let cur = self.display.parse::<f64>().unwrap_or(0.0);
                if let (Some(acc), Some(op)) = (self.accumulator.take(), self.pending_op.take()) {
                    let res = apply_op(acc, cur, op);
                    self.display = format_calc(res);
                }
                self.reset_on_digit = true;
            }
            "." => {
                if self.reset_on_digit {
                    self.display = "0.".to_owned();
                    self.reset_on_digit = false;
                } else if !self.display.contains('.') {
                    self.display.push('.');
                }
            }
            d => {
                if self.reset_on_digit || self.display == "0" {
                    self.display = d.to_owned();
                    self.reset_on_digit = false;
                } else if self.display.len() < 14 {
                    self.display.push_str(d);
                }
            }
        }
    }
}

fn apply_op(a: f64, b: f64, op: char) -> f64 {
    match op {
        '+' => a + b,
        '-' => a - b,
        '*' => a * b,
        '/' => {
            if b.abs() < f64::EPSILON {
                f64::NAN
            } else {
                a / b
            }
        }
        _ => b,
    }
}

fn format_calc(v: f64) -> String {
    if !v.is_finite() {
        return "Err".to_owned();
    }
    if (v - v.round()).abs() < 1e-9 && v.abs() < 1e12 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

/// Sends a Roku/Hisense ECP keypress asynchronously to `http://<ip>:8060/keypress/<key>`.
/// Sends a TV remote keypress over the LAN. No-op on web (no LAN sockets).
#[cfg(not(target_arch = "wasm32"))]
pub fn send_tv_remote_key(tv_ip: &str, key: &'static str) {
    let ip = tv_ip.trim().to_owned();
    if ip.is_empty() {
        return;
    }
    let _ = thread::Builder::new()
        .name("tv-remote-cmd".to_owned())
        .spawn(move || {
            let url = format!("http://{ip}:8060/keypress/{key}");
            let agent = ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(2))
                .timeout_read(Duration::from_secs(2))
                .build();
            match agent.post(&url).call() {
                Ok(_) => log::info!("TV remote sent {key} -> {ip}"),
                Err(e) => log::warn!("TV remote {key} -> {ip} failed: {e}"),
            }
        });
}

/// Web fallback: TV remote keypress is a no-op (no LAN sockets in a browser).
#[cfg(target_arch = "wasm32")]
pub fn send_tv_remote_key(_tv_ip: &str, _key: &'static str) {}

/// Paints the TechHurts circular countdown dial (ring empties as time runs down, turns red when done).
pub fn draw_timer_dial(ui: &mut egui::Ui, remaining: u64, total: u64, finished: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(64.0), Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    let r = 27.0_f32;
    let frac = if finished {
        0.0
    } else if total > 0 {
        (remaining as f32 / total as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };

    // Track ring
    p.circle_stroke(
        c,
        r,
        Stroke::new(5.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 40)),
    );

    // Active progress arc (drawn as smooth polyline segments)
    let segments = 48usize;
    let active_segs = ((segments as f32) * frac).round() as usize;
    let arc_col = if finished {
        Color32::from_rgb(239, 68, 68)
    } else {
        Color32::from_rgb(251, 191, 36)
    };
    if active_segs > 0 {
        let mut pts = Vec::with_capacity(active_segs + 1);
        for i in 0..=active_segs {
            let angle = -std::f32::consts::FRAC_PI_2
                + (i as f32 / segments as f32) * std::f32::consts::TAU;
            pts.push(Pos2::new(c.x + r * angle.cos(), c.y + r * angle.sin()));
        }
        p.add(egui::Shape::line(pts, Stroke::new(5.0_f32, arc_col)));
    } else if finished {
        p.circle_stroke(c, r, Stroke::new(5.0_f32, arc_col));
    }

    let label = if finished {
        "DONE".to_owned()
    } else if remaining > 0 {
        format!("{:02}:{:02}", remaining / 60, remaining % 60)
    } else {
        "00:00".to_owned()
    };
    p.text(
        c,
        egui::Align2::CENTER_CENTER,
        RichText::new(label).text(),
        egui::FontId::proportional(13.0),
        Color32::WHITE,
    );
}

/// Renders a circular 64x64 alarm clock dial matching [`draw_timer_dial`].
pub fn draw_alarm_dial(
    ui: &mut egui::Ui,
    hour: u8,
    minute: u8,
    enabled: bool,
    ringing: bool,
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(64.0), Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    let r = 27.0_f32;

    let ring_col = if ringing {
        Color32::from_rgb(239, 68, 68)
    } else if enabled {
        Color32::from_rgb(56, 189, 248)
    } else {
        Color32::from_rgba_unmultiplied(255, 255, 255, 40)
    };
    p.circle_stroke(c, r, Stroke::new(5.0_f32, ring_col));

    let h12 = match hour % 12 {
        0 => 12,
        n => n,
    };
    let ampm = if hour < 12 { "AM" } else { "PM" };
    if ringing {
        p.text(
            c,
            egui::Align2::CENTER_CENTER,
            "RING!",
            egui::FontId::proportional(13.0),
            Color32::WHITE,
        );
    } else {
        p.text(
            Pos2::new(c.x, c.y - 6.0),
            egui::Align2::CENTER_CENTER,
            format!("{h12}:{minute:02}"),
            egui::FontId::proportional(13.0),
            Color32::WHITE,
        );
        p.text(
            Pos2::new(c.x, c.y + 9.0),
            egui::Align2::CENTER_CENTER,
            ampm,
            egui::FontId::proportional(10.0),
            Color32::from_rgba_unmultiplied(226, 232, 240, 220),
        );
    }
}

/// Shared download progress and result for the fullscreen high-res GOES East inspector.
#[derive(Default)]
struct HiResShared {
    loading: bool,
    progress: f32,
    status: String,
    pending_image: Option<ColorImage>,
    error: Option<String>,
}

/// Fullscreen pan-and-zoom high-resolution GOES East satellite inspector.
pub struct GoesInspector {
    pub open: bool,
    shared: Arc<Mutex<HiResShared>>,
    pub hires_tex: Option<TextureHandle>,
    pub zoom: f32,
    pub pan: Vec2,
    pub progress: f32,
    pub loading: bool,
    pub status: String,
}

impl Default for GoesInspector {
    fn default() -> Self {
        Self {
            open: false,
            shared: Arc::new(Mutex::new(HiResShared::default())),
            hires_tex: None,
            zoom: 1.4,
            pan: Vec2::ZERO,
            progress: 0.0,
            loading: false,
            status: String::new(),
        }
    }
}

impl GoesInspector {
    /// Opens the fullscreen inspector and triggers a fresh high-res GOES-19 download.
    pub fn open_and_fetch(&mut self) {
        self.open = true;
        self.zoom = 1.6;
        self.pan = Vec2::ZERO;
        self.hires_tex = None;
        self.loading = true;
        self.progress = 0.0;
        self.status = "Connecting to NOAA GOES-19 (5424x5424)...".to_owned();

        if let Ok(mut sh) = self.shared.lock() {
            sh.loading = true;
            sh.progress = 0.0;
            sh.status = self.status.clone();
            sh.pending_image = None;
            sh.error = None;
        }

        let sh = Arc::clone(&self.shared);
        #[cfg(not(target_arch = "wasm32"))]
        let _ = thread::Builder::new()
            .name("goes-hires-dl".to_owned())
            .spawn(move || {
                if let Err(e) = download_goes_hires(&sh) {
                    log::warn!("GOES high-res download failed: {e:#}");
                    if let Ok(mut s) = sh.lock() {
                        s.loading = false;
                        s.error = Some(format!("Download failed: {e}"));
                        s.status = format!("Error: {e}");
                    }
                }
            });
        #[cfg(target_arch = "wasm32")]
        wasm_bindgen_futures::spawn_local(async move {
            if let Err(e) = download_goes_hires_web(&sh).await {
                log::warn!("GOES high-res download failed: {e:#}");
                if let Ok(mut s) = sh.lock() {
                    s.loading = false;
                    s.error = Some(format!("Download failed: {e}"));
                    s.status = format!("Error: {e}");
                }
            }
        });
    }

    /// Applies a 2-finger pinch zoom multiplier to the inspector.
    /// Only reached via the Android multi-touch pinch path.
    #[cfg(target_os = "android")]
    pub fn apply_pinch(&mut self, factor: f32) {
        if !self.open || !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let old_zoom = self.zoom.max(1.0);
        let new_zoom = (old_zoom * factor).clamp(1.0, 6.0);
        let ratio = new_zoom / old_zoom;
        self.zoom = new_zoom;
        self.pan *= ratio;
        if new_zoom <= 1.01 {
            self.pan = Vec2::ZERO;
        }
    }

    /// Closes the inspector and releases the high-res GPU texture to save VRAM.
    pub fn close(&mut self) {
        self.open = false;
        self.hires_tex = None;
        self.loading = false;
    }

    /// Syncs download progress and uploads the completed high-res image into an `egui` texture.
    pub fn sync(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        if let Ok(mut sh) = self.shared.lock() {
            self.loading = sh.loading;
            self.progress = sh.progress;
            self.status = sh.status.clone();
            if let Some(img) = sh.pending_image.take() {
                self.hires_tex = Some(ctx.load_texture(
                    "goes_east_hires",
                    img,
                    TextureOptions::LINEAR,
                ));
                self.loading = false;
                self.progress = 1.0;
            }
        }
    }
}

/// Downloads NOAA GOES-19 5424x5424 JPEG in chunks, reporting live progress `[0.0, 1.0]`.
#[cfg(not(target_arch = "wasm32"))]
fn download_goes_hires(shared: &Arc<Mutex<HiResShared>>) -> Result<()> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(60))
        .user_agent("TechHurtsGoesEast/1.0")
        .build();
    let resp = agent
        .get(GOES_EAST_HIRES_URL)
        .call()
        .context("GET GOES-19 5424x5424")?;
    let total_len: usize = resp
        .header("Content-Length")
        .and_then(|s| s.parse().ok())
        .unwrap_or(5_000_000);

    let mut reader = resp.into_reader();
    let mut bytes = Vec::with_capacity(total_len.min(16 * 1024 * 1024));
    let mut chunk = [0u8; 32768];
    loop {
        let n = reader.read(&mut chunk).context("read GOES high-res chunk")?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..n]);
        let frac = (bytes.len() as f32 / total_len.max(1) as f32).clamp(0.0, 0.90);
        if let Ok(mut sh) = shared.lock() {
            sh.progress = frac;
            sh.status = format!(
                "Downloading high-res GOES-19... {:.1} / {:.1} MB",
                bytes.len() as f32 / 1_048_576.0,
                total_len as f32 / 1_048_576.0
            );
        }
        if bytes.len() > 24 * 1024 * 1024 {
            break;
        }
    }

    if let Ok(mut sh) = shared.lock() {
        sh.progress = 0.93;
        sh.status = "Decoding 5424x5424 satellite imagery...".to_owned();
    }

    let img = image::load_from_memory(&bytes).context("decode GOES high-res JPEG")?;
    // Two-step downscale to 2560x2560 for crisp pan/zoom within Mali-G31 texture/RAM limits.
    let resized = img
        .resize(GOES_HIRES_TEX_DIM, GOES_HIRES_TEX_DIM, FilterType::Triangle)
        .to_rgba8();
    let (w, h) = resized.dimensions();
    let color_img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], resized.as_raw());

    if let Ok(mut sh) = shared.lock() {
        sh.pending_image = Some(color_img);
        sh.progress = 1.0;
        sh.loading = false;
        sh.status = format!("NOAA GOES-19 GEOCOLOR ({w}x{h}) • Pinch to zoom • Drag to pan");
    }
    Ok(())
}

/// Web fallback: satellite fetch via ureq is unavailable in the browser.
#[cfg(target_arch = "wasm32")]
fn http_get_bytes(_url: &str, _user_agent: &str) -> Result<Vec<u8>> {
    bail!("satellite imagery unavailable in browser")
}

/// Fetches a URL through the browser `fetch` API (server must send CORS headers).
#[cfg(target_arch = "wasm32")]
pub(crate) async fn web_fetch_bytes(url: &str) -> Result<Vec<u8>> {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;
    let window = web_sys::window().context("no window")?;
    let promise = window.fetch_with_str(url);
    let resp = JsFuture::from(promise)
        .await
        .map_err(|e| anyhow::anyhow!("GET {url}: {e:?}"))?;
    let resp = resp.dyn_into::<web_sys::Response>()
        .map_err(|e| anyhow::anyhow!("response not a web_sys::Response: {e:?}"))?;
    if !resp.ok() {
        bail!("{url} returned status {}", resp.status());
    }
    let buf = JsFuture::from(
        resp.array_buffer()
            .map_err(|e| anyhow::anyhow!("array_buffer failed: {e:?}"))?,
    )
    .await
    .map_err(|e| anyhow::anyhow!("read response body: {e:?}"))?;
    let bytes = js_sys::Uint8Array::new(&buf).to_vec();
    if bytes.is_empty() {
        bail!("empty response from {url}");
    }
    Ok(bytes)
}

/// Sleeps `ms` milliseconds using the browser `setTimeout` (web only).
#[cfg(target_arch = "wasm32")]
pub(crate) async fn web_sleep(ms: i32) {
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::Closure;
    use wasm_bindgen_futures::JsFuture;
    let promise = js_sys::Promise::new(&mut |resolve, _reject| {
        let resolve2 = resolve.clone();
        let closure = Closure::wrap(Box::new(move |_: wasm_bindgen::JsValue| {
            let _ = resolve2.call0(&wasm_bindgen::JsValue::NULL);
        }) as Box<dyn FnMut(wasm_bindgen::JsValue)>);
        let func = closure.as_ref().unchecked_ref();
        let _ = web_sys::window()
            .expect("window")
            .set_timeout_with_callback_and_timeout_and_arguments_0(func, ms);
        closure.forget();
    });
    JsFuture::from(promise).await.ok();
}

/// Decodes a GOES East JPEG into the TechHurts 60% North America thumbnail.
#[cfg(target_arch = "wasm32")]
fn goes_frame_from_bytes(bytes: &[u8]) -> Result<SatFrame> {
    let img = image::load_from_memory(bytes).context("decode GOES East JPEG")?;
    // Match TechHurts CropConfig default: top-left 60% x 60% (North America).
    let cw = ((img.width() as f32) * 0.60).round().max(16.0) as u32;
    let ch = ((img.height() as f32) * 0.60).round().max(16.0) as u32;
    let cropped = img.crop_imm(0, 0, cw, ch);
    let resized = cropped
        .resize_exact(SAT_THUMB_DIM, SAT_THUMB_DIM, FilterType::Triangle)
        .to_rgba8();
    let (w, h) = resized.dimensions();
    let color_img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], resized.as_raw());
    Ok(SatFrame {
        image: color_img,
        updated_label: "NOAA GOES-19 • North America".to_owned(),
    })
}

/// Web satellite worker: polls GOES East via `fetch` every 10 minutes when enabled.
/// Himawari is NOT fetched on web (CIRA SLIDER sends no CORS headers): the widget
/// shows the substitution notice instead of looping on fetch errors.
#[cfg(target_arch = "wasm32")]
async fn sat_worker_loop_web(shared: Arc<Mutex<SatShared>>) {
    let mut last_goes: Option<Instant> = None;
    loop {
        let want_goes = shared.lock().map(|s| s.want_goes).unwrap_or(false);
        if want_goes && last_goes.is_none_or(|t| t.elapsed() >= SAT_REFRESH_INTERVAL) {
            match web_fetch_bytes(GOES_EAST_URL).await.and_then(|b| goes_frame_from_bytes(&b)) {
                Ok(frame) => {
                    log::info!("GOES East satellite frame updated");
                    if let Ok(mut s) = shared.lock() {
                        s.goes_pending = Some(frame);
                        s.goes_error = None;
                    }
                    last_goes = Some(Instant::now());
                }
                Err(e) => {
                    log::warn!("GOES East fetch failed: {e:#}");
                    if let Ok(mut s) = shared.lock() {
                        s.goes_error = Some(format!("{e}"));
                    }
                    last_goes = Some(Instant::now());
                }
            }
        }
        if let Ok(mut s) = shared.lock()
            && s.want_himawari
            && s.himawari_error.is_none()
        {
            s.himawari_error = Some("Himawari unavailable in browser (no CORS)".to_owned());
        }
        web_sleep(2000).await;
    }
}

/// Web hi-res GOES East download for the fullscreen inspector (no chunk progress;
/// the browser `fetch` gives the whole body at once).
#[cfg(target_arch = "wasm32")]
async fn download_goes_hires_web(shared: &Arc<Mutex<HiResShared>>) -> Result<()> {
    if let Ok(mut sh) = shared.lock() {
        sh.status = "Downloading high-res GOES-19...".to_owned();
    }
    let bytes = web_fetch_bytes(GOES_EAST_HIRES_URL).await?;
    if let Ok(mut sh) = shared.lock() {
        sh.progress = 0.93;
        sh.status = "Decoding 5424x5424 satellite imagery...".to_owned();
    }
    let img = image::load_from_memory(&bytes).context("decode GOES high-res JPEG")?;
    let resized = img
        .resize(GOES_HIRES_TEX_DIM, GOES_HIRES_TEX_DIM, FilterType::Triangle)
        .to_rgba8();
    let (w, h) = resized.dimensions();
    let color_img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], resized.as_raw());
    if let Ok(mut sh) = shared.lock() {
        sh.pending_image = Some(color_img);
        sh.progress = 1.0;
        sh.loading = false;
        sh.status = format!("NOAA GOES-19 GEOCOLOR ({w}x{h}) • Pinch to zoom • Drag to pan");
    }
    Ok(())
}
