//! Shared per-frame state for the PictureFrame main loop.
//!
//! All loop-state locals that were previously declared inside `android_main`
//! live here so the same state can be driven from native, Linux and web
//! entry points. GL/EGL objects (`egl`, `display`, `surface`, `gl`, painters)
//! stay platform-side and are NOT part of this struct.

use std::sync::{Arc, Mutex};
use crate::time::Instant;

use crate::config::FrameConfig;
use crate::net_services::ZipLookupResult;
use crate::photos::{DecodeSlot, DecodedPhoto, PhotoQueue};
use crate::radio::{AlarmRinger, RadioPlayer};
use crate::renderer::Slide;
use crate::ui::{HoldDetector, OverlayMode, SettingsUiState};
use crate::widgets::WidgetState;

/// Which slide swap to commit once a card-swipe animation finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SwipeCommit {
    None,
    Next,
    Prev,
}

/// Active card-carousel settle or spring-back animation.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SwipeAnim {
    pub start_px: f32,
    pub target_px: f32,
    pub elapsed: f32,
    pub duration: f32,
    pub commit: SwipeCommit,
}

impl SwipeAnim {
    /// Returns the eased current horizontal card offset in pixels.
    pub fn current_offset(&self) -> f32 {
        let t = (self.elapsed / self.duration.max(0.01)).clamp(0.0, 1.0);
        // Cubic ease-out for natural physical deceleration.
        let eased = 1.0 - (1.0 - t).powi(3);
        self.start_px + (self.target_px - self.start_px) * eased
    }

    /// Returns whether the animation has reached its target.
    pub fn is_done(&self) -> bool {
        self.elapsed >= self.duration
    }
}

/// All mutable state shared by the main frame loop.
pub(crate) struct FrameState {
    pub cfg: FrameConfig,
    pub draft_cfg: FrameConfig,
    pub egui_ctx: egui::Context,
    pub clock_ctx: egui::Context,
    pub queue: PhotoQueue,
    pub widget_state: WidgetState,
    pub net_services: crate::net_services::NetServices,
    pub mdns: crate::mdns::MdnsBroadcaster,
    pub web_server: crate::webserver::WebServer,
    pub quickshare: crate::quickshare::QuickShareService,
    pub gdrive: crate::gdrive::GDriveSync,
    pub radio: RadioPlayer,
    pub alarm_ringer: AlarmRinger,

    // 3-slot GPU slide carousel + cross-fade outgoing slide.
    pub prev_slide: Option<Slide>,
    pub current: Option<Slide>,
    pub next_slide: Option<Slide>,
    pub outgoing: Option<Slide>,

    // Embedded Samsung/Pixel Motion Photo playback state.
    pub motion_player: crate::motion_photo::MotionPlayer,
    pub motion_slide: Option<Slide>,

    // Pending CPU-decoded buffers awaiting texture upload.
    pub pending_prev: Option<DecodedPhoto>,
    pub pending_curr: Option<DecodedPhoto>,
    pub pending_next: Option<DecodedPhoto>,

    pub fade_elapsed: f32,
    pub swipe_anim: Option<SwipeAnim>,
    pub need_curr_reload: bool,
    pub paused: bool,
    /// Temporary fit-to-frame inspection mode triggered by pinching in on a photo;
    /// pauses the slideshow and shows the entire uncropped image until tapped.
    pub pinch_fit_active: bool,
    pub last_error: Option<String>,

    pub overlay_mode: OverlayMode,
    pub hold: HoldDetector,
    pub ui_state: SettingsUiState,
    pub zip_result_slot: Arc<Mutex<Option<ZipLookupResult>>>,
    pub hud_toast: Option<(String, Instant)>,
    pub raw_input: egui::RawInput,
    /// Android multi-touch pinch state; read/written only by `android_main`.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub prev_pinch_dist: Option<f32>,
    /// Starting 2-finger distance for photo pinch-in-to-fit gesture.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub photo_pinch_start_dist: Option<f32>,
    /// Suppresses single-finger tap/swipe until all fingers lift after a photo pinch.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub pinch_suppress_until_all_up: bool,
    /// Set by `android_main` (`PollEvent::Destroy`); checked only there.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub should_quit: bool,

    pub start_time: Instant,
    /// Current animated strength (`0.0..=1.0`) of the warm Night Mode gamut filter.
    pub night_filter_strength: f32,
    /// Last backlight brightness value pushed to Android so night auto-dim only runs on changes.
    pub last_applied_brightness: Option<u8>,
    /// Only read by the native entry loops (`android_main`, Linux, web tick).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub last_tick: Instant,
}

impl FrameState {
    /// Builds the shared frame state from the config directory.
    pub fn new(config_dir: &std::path::Path) -> Self {
        let cfg = FrameConfig::load(config_dir);
        let draft_cfg = cfg.clone();

        let egui_ctx = egui::Context::default();
        crate::install_nerd_font(&egui_ctx);
        egui_ctx.tessellation_options_mut(|opts| {
            opts.feathering = false;
        });

        // Dedicated egui context for the background-inverting clock FBO pass.
        let clock_ctx = egui::Context::default();
        crate::install_nerd_font(&clock_ctx);
        clock_ctx.tessellation_options_mut(|opts| {
            opts.feathering = false;
        });

        let mut queue = PhotoQueue::new(&cfg.photo_dir, config_dir, cfg.order, &cfg.hidden_photos);
        queue.request_slot(DecodeSlot::Current);
        let ui_state = SettingsUiState::new(&cfg.photo_dir, cfg.brightness);
        let photo_dir = cfg.photo_dir.clone();
        let quickshare_name = cfg.quickshare_name.clone();
        let qs_enabled = cfg.quickshare_enabled;
        let qs_auto_accept = cfg.quickshare_auto_accept;
        let web_enabled = cfg.web_server_enabled;
        let web_port = cfg.web_port;
        let web_password = cfg.web_password.clone();
        let authorized_users = cfg.authorized_users.clone();
        let weather_lat = cfg.weather_lat;
        let weather_lon = cfg.weather_lon;
        let adb_debug = cfg.adb_debug_enabled;
        let mdns_slug = cfg.mdns_slug();
        let gdrive_urls = cfg.gdrive_urls.clone();

        Self {
            cfg,
            draft_cfg,
            egui_ctx,
            clock_ctx,
            queue,
            widget_state: WidgetState::new(&photo_dir),
            net_services: crate::net_services::NetServices::start(weather_lat, weather_lon),
            mdns: crate::mdns::MdnsBroadcaster::start(adb_debug, mdns_slug),
            web_server: crate::webserver::WebServer::start(
                web_enabled,
                web_port,
                photo_dir.clone(),
                web_password.clone(),
                authorized_users.clone(),
            ),
            quickshare: crate::quickshare::QuickShareService::start(
                qs_enabled,
                qs_auto_accept,
                quickshare_name.clone(),
                photo_dir.clone(),
            ),
            gdrive: crate::gdrive::GDriveSync::start(
                gdrive_urls,
                photo_dir.clone(),
                config_dir.to_path_buf(),
            ),
            radio: RadioPlayer::new(),
            alarm_ringer: AlarmRinger::default(),
            prev_slide: None,
            current: None,
            next_slide: None,
            outgoing: None,
            motion_player: crate::motion_photo::MotionPlayer::default(),
            motion_slide: None,
            pending_prev: None,
            pending_curr: None,
            pending_next: None,
            fade_elapsed: 0.0,
            swipe_anim: None,
            need_curr_reload: false,
            paused: false,
            pinch_fit_active: false,
            last_error: None,
            overlay_mode: OverlayMode::Hidden,
            hold: HoldDetector::default(),
            ui_state,
            zip_result_slot: Arc::new(Mutex::new(None)),
            hud_toast: None,
            raw_input: egui::RawInput::default(),
            prev_pinch_dist: None,
            photo_pinch_start_dist: None,
            pinch_suppress_until_all_up: false,
            should_quit: false,
            start_time: Instant::now(),
            night_filter_strength: 0.0,
            last_applied_brightness: None,
            last_tick: Instant::now(),
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn swipe_anim_easing_and_completion() {
        let mut anim = SwipeAnim {
            start_px: 0.0,
            target_px: -1000.0,
            elapsed: 0.0,
            duration: 0.24,
            commit: SwipeCommit::Next,
        };
        assert!(!anim.is_done());
        assert!((anim.current_offset() - 0.0).abs() < 0.01);

        anim.elapsed = 0.12;
        let mid = anim.current_offset();
        // Cubic ease-out at t=0.5 is 1 - 0.125 = 0.875.
        assert!((mid - (-875.0)).abs() < 1.0, "unexpected midpoint {mid}");
        assert!(!anim.is_done());

        anim.elapsed = 0.24;
        assert!(anim.is_done());
        assert!((anim.current_offset() - (-1000.0)).abs() < 0.01);
    }

    #[test]
    fn android_main_does_not_take_slides_inside_frame_loop() {
        // Regression guard: taking `st.current` inside `while !st.should_quit`
        // wipes the active slide every frame and causes severe flickering.
        let src = include_str!("lib.rs");
        let loop_start = src
            .find("while !st.should_quit")
            .expect("android_main loop not found");
        let exit_log = src
            .find("FrameViewer exiting cleanly")
            .expect("android_main exit marker not found");
        let loop_body = &src[loop_start..exit_log];
        for forbidden in [
            "st.current.take()",
            "st.outgoing.take()",
            "st.prev_slide.take()",
            "st.next_slide.take()",
        ] {
            assert!(
                !loop_body.contains(forbidden),
                "android_main frame loop must not call `{forbidden}` every frame"
            );
        }
    }

    #[test]
    fn web_demo_sample_photos_exist_and_are_valid_jpegs() {
        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let samples_dir = manifest_dir.join("assets").join("web_samples");
        let build_script = std::fs::read_to_string(manifest_dir.join("scripts/build-web.sh"))
            .expect("scripts/build-web.sh must exist");
        assert!(
            build_script.contains("dist/samples"),
            "scripts/build-web.sh must bundle assets/web_samples into dist/samples"
        );
        for name in [
            "alpine_valley.jpg",
            "river_canyon.jpg",
            "snowy_peaks.jpg",
            "waterfall_forest.jpg",
        ] {
            let path = samples_dir.join(name);
            let bytes = std::fs::read(&path)
                .unwrap_or_else(|e| panic!("missing web sample {}: {e}", path.display()));
            assert!(
                bytes.len() > 10_000 && bytes.starts_with(&[0xFF, 0xD8]),
                "web sample {} must be a valid non-empty JPEG",
                path.display()
            );
        }
    }
}