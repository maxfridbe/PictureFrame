// Rust guideline compliant 2026-02-21

//! Fullscreen Rust picture frame for Android with Ken Burns move-fade transitions,
//! interactive card-view horizontal swiping, background-inverting clock, and press-and-hold UI.

mod calendar_ui;
mod config;
mod icons;
mod mdns;
mod net_services;
mod photos;
mod quickshare;
mod radio;
mod renderer;
mod techhurts;
mod ui;
mod webserver;
mod widgets;

use std::ffi::{CString, c_void};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(target_os = "android")]
use android_activity::input::{InputEvent, MotionAction};
#[cfg(target_os = "android")]
use android_activity::{AndroidApp, InputStatus, MainEvent, PollEvent};
#[cfg(target_os = "android")]
use khronos_egl as egl;

use crate::config::{BootTheme, ClockStyle, DisplayMode, FrameConfig};
use crate::net_services::{NetServices, ZipLookupResult};
use crate::photos::{DecodeSlot, DecodedPhoto, PhotoQueue};
use crate::radio::{AlarmRinger, RadioPlayer};
use crate::renderer::{CARD_GAP_PX, CLOCK_FBO_H, CLOCK_FBO_W, Slide, SlideRenderer};
use crate::ui::{
    GestureEvent, HoldDetector, OverlayMode, SettingsUiState, StatusSnapshot, UiAction,
    draw_overlay,
};
use crate::widgets::{
    LEFT_MARGIN, WidgetAction, WidgetState, draw_inverted_clock, draw_styled_clock,
};

/// Target frame interval for smooth 60 FPS animations (~16 ms).
const FRAME_INTERVAL: Duration = Duration::from_millis(16);

/// `RTLD_NOW` flag passed to `dlopen` when resolving GLES 2.0 symbols.
const RTLD_NOW: std::os::raw::c_int = 2;

/// Android log priority for INFO messages (`ANDROID_LOG_INFO`).
const ANDROID_LOG_INFO: i32 = 4;

/// Duration of the card-swipe settle animation in seconds.
const SWIPE_ANIM_SECS: f32 = 0.24;

#[cfg(target_os = "android")]
unsafe extern "C" {
    fn __android_log_print(
        prio: i32,
        tag: *const std::os::raw::c_char,
        fmt: *const std::os::raw::c_char,
        ...
    ) -> i32;
    fn dlopen(filename: *const std::os::raw::c_char, flag: std::os::raw::c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const std::os::raw::c_char) -> *mut c_void;
}

/// Writes a log line to Android logcat under tag `FrameViewer`.
#[cfg(target_os = "android")]
fn alog(msg: &str) {
    let Ok(c_msg) = CString::new(msg) else {
        return;
    };
    let tag = c"FrameViewer";
    let fmt = c"%s";
    // SAFETY: `tag`, `fmt`, and `c_msg` are valid NUL-terminated C strings.
    unsafe {
        __android_log_print(ANDROID_LOG_INFO, tag.as_ptr(), fmt.as_ptr(), c_msg.as_ptr());
    }
}

/// Non-Android log sink: stderr under the same tag.
#[cfg(not(target_os = "android"))]
fn alog(msg: &str) {
    eprintln!("[FrameViewer] {msg}");
}

/// Which slide swap to commit once a card-swipe animation finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwipeCommit {
    None,
    Next,
    Prev,
}

/// Active card-carousel settle or spring-back animation.
#[derive(Debug, Clone, Copy)]
struct SwipeAnim {
    start_px: f32,
    target_px: f32,
    elapsed: f32,
    duration: f32,
    commit: SwipeCommit,
}

impl SwipeAnim {
    /// Returns the eased current horizontal card offset in pixels.
    fn current_offset(&self) -> f32 {
        let t = (self.elapsed / self.duration.max(0.01)).clamp(0.0, 1.0);
        // Cubic ease-out for natural physical deceleration.
        let eased = 1.0 - (1.0 - t).powi(3);
        self.start_px + (self.target_px - self.start_px) * eased
    }

    /// Returns whether the animation has reached its target.
    fn is_done(&self) -> bool {
        self.elapsed >= self.duration
    }
}

/// Minimal `log::Log` bridge forwarding crate logs into Android logcat.
struct AndroidLogger;

impl log::Log for AndroidLogger {
    fn enabled(&self, _metadata: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        alog(&format!("[{}] {}", record.target(), record.args()));
    }

    fn flush(&self) {}
}

static LOGGER: AndroidLogger = AndroidLogger;

/// Embedded Nerd Font providing crisp icon glyphs across all menus and widgets.
const NERD_FONT_BYTES: &[u8] = include_bytes!("../assets/HackNerdFontPropo-Regular.ttf");

/// Installs the embedded Nerd Font as a primary fallback in `egui`.
fn install_nerd_font(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "nerdfont".to_owned(),
        egui::FontData::from_static(NERD_FONT_BYTES),
    );
    if let Some(fam) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        fam.push("nerdfont".to_owned());
    }
    if let Some(fam) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
        fam.push("nerdfont".to_owned());
    }
    ctx.set_fonts(fonts);
}

/// Applies the selected boot splash and boot animation theme from `/sdcard/BootThemes/<slug>/`.
fn apply_boot_theme_async(theme: BootTheme) {
    let slug = theme.slug();
    let _ = std::thread::Builder::new()
        .name("boot-theme-apply".to_owned())
        .spawn(move || {
            let cmd = format!(
                "set -e; \
                DIR=/sdcard/BootThemes/{slug}; \
                [ -f \"$DIR/logo_padded.bin\" ] && [ -f \"$DIR/bootanimation.zip\" ]; \
                dd if=\"$DIR/logo_padded.bin\" of=/dev/block/by-name/resource bs=512 seek=217 count=12151 2>/dev/null; \
                dd if=\"$DIR/logo_padded.bin\" of=/dev/block/by-name/boot bs=512 seek=47293 count=12151 2>/dev/null; \
                mount -o rw,remount /system; \
                cp \"$DIR/bootanimation.zip\" /system/media/bootanimation.zip; \
                chmod 644 /system/media/bootanimation.zip; \
                chown 0:0 /system/media/bootanimation.zip; \
                echo {slug} > /sdcard/BootThemes/active_theme.txt; \
                sync"
            );
            match std::process::Command::new("/system/xbin/su")
                .args(["0", "sh", "-c", &cmd])
                .status()
            {
                Ok(s) if s.success() => alog(&format!("Applied boot theme: {slug}")),
                Ok(s) => alog(&format!("Boot theme apply exited with {s}")),
                Err(e) => alog(&format!("Boot theme apply failed: {e}")),
            }
        });
}

/// Sets the Android screen brightness (`25..=255`) asynchronously via `su`.
fn set_screen_brightness_async(val: u8) {
    let _ = std::thread::Builder::new()
        .name("brightness-set".to_owned())
        .spawn(move || {
            let cmd = format!(
                "settings put system screen_brightness_mode 0; settings put system screen_brightness {val}"
            );
            let _ = std::process::Command::new("/system/xbin/su")
                .args(["0", "sh", "-c", &cmd])
                .status();
        });
}

/// Enables or disables TCP ADB debugging (`:5555`) asynchronously via `su`.
fn set_adb_debug_async(enabled: bool) {
    let _ = std::thread::Builder::new()
        .name("adb-debug-toggle".to_owned())
        .spawn(move || {
            let cmd = if enabled {
                "setprop service.adb.tcp.port 5555; stop adbd; start adbd"
            } else {
                "setprop service.adb.tcp.port -1; stop adbd"
            };
            let _ = std::process::Command::new("/system/xbin/su")
                .args(["0", "sh", "-c", cmd])
                .status();
            alog(&format!("ADB debug port :5555 enabled={enabled}"));
        });
}

/// Tells the Frame 159K Launcher's floating left navigation bar to hide or show.
fn set_launcher_overlay_visible(visible: bool) {
    let val = if visible { "true" } else { "false" };
    let _ = std::thread::Builder::new()
        .name("overlay-toggle".to_owned())
        .spawn(move || {
            let _ = std::process::Command::new("/system/xbin/su")
                .args([
                    "0",
                    "am",
                    "broadcast",
                    "-a",
                    "com.vibecoding.frame159klauncher.SET_OVERLAY_VISIBLE",
                    "--ez",
                    "visible",
                    val,
                ])
                .status();
        });
}

/// NativeActivity entry point invoked by `android-activity`.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(app: AndroidApp) {
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(log::LevelFilter::Info);
    alog("Starting FrameViewer (Rust GLES2 picture frame)");

    let config_dir = app
        .internal_data_path()
        .unwrap_or_else(|| PathBuf::from("/sdcard/Pictures"));
    let mut cfg = FrameConfig::load(&config_dir);
    let mut draft_cfg = cfg.clone();

    // SAFETY: `libEGL.so` is a standard Android system library loaded dynamically.
    let egl = match unsafe { egl::DynamicInstance::<egl::EGL1_4>::load_required() } {
        Ok(e) => Arc::new(e),
        Err(err) => {
            alog(&format!("Failed to load libEGL.so: {err:?}"));
            return;
        }
    };

    // SAFETY: `DEFAULT_DISPLAY` is always valid for `eglGetDisplay`.
    let Some(display) = (unsafe { egl.get_display(egl::DEFAULT_DISPLAY) }) else {
        alog("eglGetDisplay returned None");
        return;
    };
    if let Err(err) = egl.initialize(display) {
        alog(&format!("eglInitialize failed: {err:?}"));
        return;
    }

    let config_attribs = [
        egl::RENDERABLE_TYPE,
        egl::OPENGL_ES2_BIT,
        egl::SURFACE_TYPE,
        egl::WINDOW_BIT,
        egl::RED_SIZE,
        8,
        egl::GREEN_SIZE,
        8,
        egl::BLUE_SIZE,
        8,
        egl::ALPHA_SIZE,
        8,
        egl::NONE,
    ];
    let Ok(Some(egl_config)) = egl.choose_first_config(display, &config_attribs) else {
        alog("No suitable EGL config found");
        return;
    };

    let ctx_attribs = [egl::CONTEXT_CLIENT_VERSION, 2, egl::NONE];
    let Ok(egl_ctx) = egl.create_context(display, egl_config, None, &ctx_attribs) else {
        alog("eglCreateContext failed");
        return;
    };

    // SAFETY: `libGLESv2.so` is a standard Android system library.
    let gles2_lib = unsafe { dlopen(c"libGLESv2.so".as_ptr(), RTLD_NOW) };

    let egui_ctx = egui::Context::default();
    install_nerd_font(&egui_ctx);
    egui_ctx.tessellation_options_mut(|opts| {
        opts.feathering = false;
    });

    // Dedicated egui context for the background-inverting clock FBO pass.
    let clock_ctx = egui::Context::default();
    install_nerd_font(&clock_ctx);
    clock_ctx.tessellation_options_mut(|opts| {
        opts.feathering = false;
    });

    let mut queue = PhotoQueue::new(&cfg.photo_dir, &config_dir, cfg.order, &cfg.hidden_photos);
    queue.request_slot(DecodeSlot::Current);
    let mut widget_state = WidgetState::new(&cfg.photo_dir);
    let net_services = NetServices::start(cfg.weather_lat, cfg.weather_lon);
    let mdns = mdns::MdnsBroadcaster::start(cfg.adb_debug_enabled, cfg.mdns_slug());
    let web_server = webserver::WebServer::start(
        cfg.web_server_enabled,
        cfg.web_port,
        cfg.photo_dir.clone(),
        cfg.web_password.clone(),
        cfg.authorized_users.clone(),
    );
    let quickshare = quickshare::QuickShareService::start(
        cfg.quickshare_enabled,
        cfg.quickshare_auto_accept,
        cfg.quickshare_name.clone(),
        cfg.photo_dir.clone(),
    );
    let mut radio = RadioPlayer::new();
    let mut alarm_ringer = AlarmRinger::default();

    let mut surface: Option<egl::Surface> = None;
    let mut gl: Option<Arc<glow::Context>> = None;
    let mut slide_renderer: Option<SlideRenderer> = None;
    let mut egui_painter: Option<egui_glow::Painter> = None;
    let mut clock_painter: Option<egui_glow::Painter> = None;

    let mut width: i32 = 1920;
    let mut height: i32 = 1080;

    // 3-slot GPU slide carousel + cross-fade outgoing slide.
    let mut prev_slide: Option<Slide> = None;
    let mut current: Option<Slide> = None;
    let mut next_slide: Option<Slide> = None;
    let mut outgoing: Option<Slide> = None;

    // Pending CPU-decoded buffers awaiting active EGL surface for texture upload.
    let mut pending_prev: Option<DecodedPhoto> = None;
    let mut pending_curr: Option<DecodedPhoto> = None;
    let mut pending_next: Option<DecodedPhoto> = None;

    let mut fade_elapsed: f32 = 0.0;
    let mut swipe_anim: Option<SwipeAnim> = None;
    let mut need_curr_reload = false;
    let mut paused = false;
    let mut last_error: Option<String> = None;

    let mut overlay_mode = OverlayMode::Hidden;
    let mut hold = HoldDetector::default();
    let mut ui_state = SettingsUiState::new(&cfg.photo_dir, cfg.brightness);
    let zip_result_slot: Arc<std::sync::Mutex<Option<ZipLookupResult>>> =
        Arc::new(std::sync::Mutex::new(None));
    let mut hud_toast: Option<(String, Instant)> = None;
    let mut raw_input = egui::RawInput::default();
    let mut prev_pinch_dist: Option<f32> = None;
    let mut should_quit = false;

    let start_time = Instant::now();
    let mut last_tick = Instant::now();

    while !should_quit {
        let now = Instant::now();
        let dt = (now - last_tick).as_secs_f32().min(0.1);
        last_tick = now;

        let poll_timeout = if surface.is_some() {
            Some(Duration::ZERO)
        } else {
            Some(Duration::from_millis(50))
        };

        app.poll_events(poll_timeout, |poll_event| match poll_event {
            PollEvent::Main(MainEvent::InitWindow { .. } | MainEvent::Resume { .. }) => {
                set_launcher_overlay_visible(false);
                if let Some(native_win) = app.native_window() {
                    width = native_win.width();
                    height = native_win.height();
                    alog(&format!("Window ready: {width}x{height}"));

                    if surface.is_none() {
                        let win_ptr = native_win.ptr().as_ptr().cast::<c_void>();
                        // SAFETY: `win_ptr` is a valid `ANativeWindow*` owned by `app`.
                        match unsafe {
                            egl.create_window_surface(display, egl_config, win_ptr, None)
                        } {
                            Ok(s) => {
                                if egl
                                    .make_current(display, Some(s), Some(s), Some(egl_ctx))
                                    .is_ok()
                                {
                                    let _ = egl.swap_interval(display, 1);
                                    surface = Some(s);
                                    if gl.is_none() {
                                        let egl_clone = Arc::clone(&egl);
                                        // SAFETY: EGL context is current on this thread.
                                        let glow_ctx = Arc::new(unsafe {
                                            glow::Context::from_loader_function(move |name| {
                                                if let Some(p) = egl_clone.get_proc_address(name) {
                                                    return p as *const _;
                                                }
                                                if !gles2_lib.is_null() {
                                                    if let Ok(cn) = CString::new(name) {
                                                        let sym = dlsym(gles2_lib, cn.as_ptr());
                                                        if !sym.is_null() {
                                                            return sym as *const _;
                                                        }
                                                    }
                                                }
                                                std::ptr::null()
                                            })
                                        });
                                        match SlideRenderer::new(Arc::clone(&glow_ctx)) {
                                            Ok(r) => slide_renderer = Some(r),
                                            Err(e) => alog(&format!("SlideRenderer error: {e:#}")),
                                        }
                                        match egui_glow::Painter::new(
                                            Arc::clone(&glow_ctx),
                                            "",
                                            Some(egui_glow::ShaderVersion::Es100),
                                            false,
                                        ) {
                                            Ok(p) => egui_painter = Some(p),
                                            Err(e) => alog(&format!("egui_glow error: {e:?}")),
                                        }
                                        match egui_glow::Painter::new(
                                            Arc::clone(&glow_ctx),
                                            "",
                                            Some(egui_glow::ShaderVersion::Es100),
                                            false,
                                        ) {
                                            Ok(p) => clock_painter = Some(p),
                                            Err(e) => {
                                                alog(&format!("egui_glow(clock) error: {e:?}"))
                                            }
                                        }
                                        gl = Some(glow_ctx);
                                    }
                                }
                            }
                            Err(e) => alog(&format!("create_window_surface failed: {e:?}")),
                        }
                    }
                }
            }
            PollEvent::Main(MainEvent::TerminateWindow { .. } | MainEvent::Pause) => {
                set_launcher_overlay_visible(true);
                if let Some(s) = surface.take() {
                    let _ = egl.make_current(display, None, None, None);
                    let _ = egl.destroy_surface(display, s);
                }
            }
            PollEvent::Main(MainEvent::WindowResized { .. }) => {
                if let Some(native_win) = app.native_window() {
                    width = native_win.width();
                    height = native_win.height();
                }
            }
            PollEvent::Main(MainEvent::Destroy) => {
                should_quit = true;
            }
            _ => {}
        });

        let pending_pair = web_server.pending_pair();
        let pending_quickshare = quickshare.pending();
        let quickshare_converting = quickshare.converting();
        let modal_open =
            widget_state.is_modal_open(pending_pair.is_some(), pending_quickshare.is_some());

        // Drain Android touch events and route to gesture detector, widget proximity, and egui.
        let mut pending_gesture: Option<GestureEvent> = None;
        if let Ok(mut iter) = app.input_events_iter() {
            while iter.next(|event| {
                if let InputEvent::MotionEvent(me) = event {
                    let action = me.action();
                    let ptr = me.pointer_at_index(me.pointer_index());
                    let x = ptr.x();
                    let y = ptr.y();
                    let pos = egui::pos2(x, y);

                    if overlay_mode == OverlayMode::Hidden && !modal_open {
                        match action {
                            MotionAction::Down => {
                                widget_state.on_touch_down(x, y);
                                if !widget_state.is_holding_or_dragging() {
                                    hold.on_down(x, y);
                                }
                                if cfg.display_mode == DisplayMode::Widgets {
                                    raw_input.events.push(egui::Event::PointerMoved(pos));
                                    raw_input.events.push(egui::Event::PointerButton {
                                        pos,
                                        button: egui::PointerButton::Primary,
                                        pressed: true,
                                        modifiers: egui::Modifiers::NONE,
                                    });
                                }
                            }
                            MotionAction::Move => {
                                widget_state.on_touch_move(x, y);
                                if !widget_state.is_holding_or_dragging() {
                                    hold.on_move(x, y);
                                } else {
                                    hold.cancel();
                                }
                                if cfg.display_mode == DisplayMode::Widgets {
                                    raw_input.events.push(egui::Event::PointerMoved(pos));
                                }
                            }
                            MotionAction::Up => {
                                let was_widget_drag = widget_state.is_holding_or_dragging();
                                widget_state.on_touch_up();
                                if !was_widget_drag {
                                    if let Some(gev) = hold.on_up(x, y, width.max(1) as f32) {
                                        pending_gesture = Some(gev);
                                    }
                                } else {
                                    hold.cancel();
                                }
                                if cfg.display_mode == DisplayMode::Widgets {
                                    raw_input.events.push(egui::Event::PointerMoved(pos));
                                    raw_input.events.push(egui::Event::PointerButton {
                                        pos,
                                        button: egui::PointerButton::Primary,
                                        pressed: false,
                                        modifiers: egui::Modifiers::NONE,
                                    });
                                }
                            }
                            MotionAction::Cancel => {
                                widget_state.on_touch_up();
                                hold.cancel();
                                if cfg.display_mode == DisplayMode::Widgets {
                                    raw_input.events.push(egui::Event::PointerButton {
                                        pos,
                                        button: egui::PointerButton::Primary,
                                        pressed: false,
                                        modifiers: egui::Modifiers::NONE,
                                    });
                                }
                            }
                            _ => {}
                        }
                    } else {
                        hold.cancel();
                        // 2-finger pinch-to-zoom for the fullscreen GOES East satellite inspector.
                        let pinch_active = widget_state.is_goes_inspector_open()
                            && me.pointer_count() >= 2;
                        if pinch_active {
                            let p0 = me.pointer_at_index(0);
                            let p1 = me.pointer_at_index(1);
                            let dist = ((p1.x() - p0.x()).hypot(p1.y() - p0.y())).max(1.0);
                            match action {
                                MotionAction::PointerDown => {
                                    prev_pinch_dist = Some(dist);
                                    // End any single-finger drag in egui so pan doesn't jump.
                                    raw_input.events.push(egui::Event::PointerButton {
                                        pos,
                                        button: egui::PointerButton::Primary,
                                        pressed: false,
                                        modifiers: egui::Modifiers::NONE,
                                    });
                                }
                                MotionAction::Move => {
                                    if let Some(prev) = prev_pinch_dist {
                                        if prev > 10.0 {
                                            let factor = (dist / prev).clamp(0.85, 1.18);
                                            widget_state.apply_goes_pinch(factor);
                                        }
                                    }
                                    prev_pinch_dist = Some(dist);
                                }
                                MotionAction::PointerUp
                                | MotionAction::Up
                                | MotionAction::Cancel => {
                                    prev_pinch_dist = None;
                                }
                                _ => {}
                            }
                        } else {
                            if me.pointer_count() < 2 {
                                prev_pinch_dist = None;
                            }
                            match action {
                                MotionAction::Down => {
                                    raw_input.events.push(egui::Event::PointerMoved(pos));
                                    raw_input.events.push(egui::Event::PointerButton {
                                        pos,
                                        button: egui::PointerButton::Primary,
                                        pressed: true,
                                        modifiers: egui::Modifiers::NONE,
                                    });
                                }
                                MotionAction::Move => {
                                    raw_input.events.push(egui::Event::PointerMoved(pos));
                                }
                                MotionAction::Up | MotionAction::Cancel => {
                                    raw_input.events.push(egui::Event::PointerMoved(pos));
                                    raw_input.events.push(egui::Event::PointerButton {
                                        pos,
                                        button: egui::PointerButton::Primary,
                                        pressed: false,
                                        modifiers: egui::Modifiers::NONE,
                                    });
                                }
                                _ => {}
                            }
                        }
                    }
                    InputStatus::Handled
                } else {
                    InputStatus::Unhandled
                }
            }) {}
        }

        if overlay_mode == OverlayMode::Hidden
            && !modal_open
            && !widget_state.is_holding_or_dragging()
            && hold.poll_triggered()
        {
            overlay_mode = OverlayMode::Menu;
            hold.cancel();
        }

        // Poll events from the embedded LAN Web Portal (photo uploads, events, authorized users).
        while let Some(ev) = web_server.try_recv() {
            match ev {
                webserver::WebEvent::ShowPhoto(path) => {
                    alog(&format!("Web upload -> showing immediately: {}", path.display()));
                    queue.insert_and_select(path);
                    pending_curr = None;
                    pending_next = None;
                    pending_prev = None;
                    if surface.is_some() {
                        if let Some(g) = gl.as_ref() {
                            if let Some(s) = next_slide.take() {
                                s.destroy(g);
                            }
                            if let Some(s) = prev_slide.take() {
                                s.destroy(g);
                            }
                        }
                    }
                    need_curr_reload = true;
                }
                webserver::WebEvent::UpdateEvents(items) => {
                    alog(&format!("Web portal updated calendar events ({} items)", items.len()));
                    widget_state.set_upcoming_events(items);
                }
                webserver::WebEvent::UsersChanged(users) => {
                    alog(&format!("Web portal authorized users updated ({})", users.len()));
                    cfg.authorized_users = users.clone();
                    draft_cfg.authorized_users = users;
                    cfg.save(&config_dir);
                }
            }
        }

        // Poll events from the embedded Android Quick Share receiver.
        while let Some(ev) = quickshare.try_recv() {
            match ev {
                quickshare::QuickShareEvent::PhotoReceived(path) => {
                    alog(&format!(
                        "Quick Share -> showing immediately: {}",
                        path.display()
                    ));
                    queue.insert_and_select(path);
                    pending_curr = None;
                    pending_next = None;
                    pending_prev = None;
                    if surface.is_some() {
                        if let Some(g) = gl.as_ref() {
                            if let Some(s) = outgoing.take() {
                                s.destroy(g);
                            }
                            if let Some(s) = next_slide.take() {
                                s.destroy(g);
                            }
                            if let Some(s) = prev_slide.take() {
                                s.destroy(g);
                            }
                        }
                    }
                    if let Some(s) = current.as_mut() {
                        s.elapsed = 0.0;
                    }
                    swipe_anim = None;
                    fade_elapsed = 0.0;
                    need_curr_reload = true;
                    hud_toast = Some(("Quick Share Received".to_owned(), Instant::now()));
                }
                quickshare::QuickShareEvent::CalendarUpdated { added, events } => {
                    alog(&format!("Quick Share imported {added} calendar event(s)"));
                    let first_ev = events.first().cloned();
                    widget_state.set_upcoming_events(events);
                    if added > 0 {
                        if let Some(ev) = first_ev {
                            let snap = net_services.snapshot();
                            widget_state.open_calendar_to_event(
                                &ev.when,
                                Some(ev.title),
                                cfg.tz_offset_hours,
                                &snap,
                            );
                        }
                    }
                    hud_toast = Some((
                        format!("Calendar +{added} event(s)"),
                        Instant::now(),
                    ));
                }
            }
        }

        // Poll completed async ZIP lookup result.
        if let Ok(mut slot) = zip_result_slot.lock() {
            if let Some(z) = slot.take() {
                ui_state.zip_status = z.label.clone();
                if z.ok {
                    cfg.weather_lat = z.lat;
                    cfg.weather_lon = z.lon;
                    cfg.tz_offset_hours = z.tz_offset;
                    draft_cfg.weather_lat = z.lat;
                    draft_cfg.weather_lon = z.lon;
                    draft_cfg.tz_offset_hours = z.tz_offset;
                    cfg.save(&config_dir);
                }
            }
        }

        // Collect completed background decodes into their respective slots.
        if let Some((slot, decoded_res)) = queue.try_recv() {
            match decoded_res {
                Ok(decoded) => {
                    last_error = None;
                    match slot {
                        DecodeSlot::Current => pending_curr = Some(decoded),
                        DecodeSlot::Next => pending_next = Some(decoded),
                        DecodeSlot::Prev => pending_prev = Some(decoded),
                    }
                }
                Err(err) => {
                    alog(&format!("Decode error ({slot:?}, skipping): {err}"));
                    last_error = Some(err);
                    if slot == DecodeSlot::Current && queue.len() > 1 {
                        queue.advance_index();
                    }
                }
            }
        }

        // Upload any pending decoded photos to GL textures ONLY while EGL surface is bound.
        if surface.is_some() {
            if let Some(g) = gl.as_ref() {
                if let Some(decoded) = pending_curr.take() {
                    match Slide::from_decoded(g, decoded, cfg.motion) {
                        Ok(s) => {
                            if let Some(old) = current.replace(s) {
                                old.destroy(g);
                            }
                            need_curr_reload = false;
                        }
                        Err(e) => alog(&format!("Texture upload (curr) error: {e:#}")),
                    }
                }
                if let Some(decoded) = pending_next.take() {
                    match Slide::from_decoded(g, decoded, cfg.motion) {
                        Ok(s) => {
                            if let Some(old) = next_slide.replace(s) {
                                old.destroy(g);
                            }
                        }
                        Err(e) => alog(&format!("Texture upload (next) error: {e:#}")),
                    }
                }
                if let Some(decoded) = pending_prev.take() {
                    match Slide::from_decoded(g, decoded, cfg.motion) {
                        Ok(s) => {
                            if let Some(old) = prev_slide.replace(s) {
                                old.destroy(g);
                            }
                        }
                        Err(e) => alog(&format!("Texture upload (prev) error: {e:#}")),
                    }
                }
            }
        }

        // Keep prev, current, and next slots continuously pre-decoded in the background.
        if !queue.is_decoding() && !queue.is_empty() {
            if (current.is_none() || need_curr_reload) && pending_curr.is_none() {
                queue.request_slot(DecodeSlot::Current);
            } else if queue.len() > 1 && next_slide.is_none() && pending_next.is_none() {
                queue.request_slot(DecodeSlot::Next);
            } else if queue.len() > 1 && prev_slide.is_none() && pending_prev.is_none() {
                queue.request_slot(DecodeSlot::Prev);
            }
        }

        // Advance active card-swipe animation (always animates, even while paused or in menu).
        let live_drag = hold.live_drag_dx();
        if live_drag.is_some() {
            swipe_anim = None;
            if let (Some(old), Some(g)) = (outgoing.take(), gl.as_ref()) {
                if surface.is_some() {
                    old.destroy(g);
                }
            }
        } else if let Some(mut anim) = swipe_anim {
            anim.elapsed += dt;
            if anim.is_done() {
                swipe_anim = None;
                if surface.is_some() {
                    if let Some(g) = gl.as_ref() {
                        match anim.commit {
                            SwipeCommit::Next => {
                                if let Some(old_out) = outgoing.take() {
                                    old_out.destroy(g);
                                }
                                if let Some(old_prev) = prev_slide.take() {
                                    old_prev.destroy(g);
                                }
                                if let Some(mut curr) = current.take() {
                                    curr.elapsed = 0.0;
                                    prev_slide = Some(curr);
                                }
                                current = next_slide.take();
                                if let Some(s) = current.as_mut() {
                                    s.elapsed = 0.0;
                                }
                                pending_next = None;
                                queue.advance_index();
                            }
                            SwipeCommit::Prev => {
                                if let Some(old_out) = outgoing.take() {
                                    old_out.destroy(g);
                                }
                                if let Some(old_next) = next_slide.take() {
                                    old_next.destroy(g);
                                }
                                if let Some(mut curr) = current.take() {
                                    curr.elapsed = 0.0;
                                    next_slide = Some(curr);
                                }
                                current = prev_slide.take();
                                if let Some(s) = current.as_mut() {
                                    s.elapsed = 0.0;
                                }
                                pending_prev = None;
                                queue.retreat_index();
                            }
                            SwipeCommit::None => {}
                        }
                    }
                }
            } else {
                swipe_anim = Some(anim);
            }
        }

        let carousel_offset: Option<f32> = live_drag.or_else(|| swipe_anim.map(|a| a.current_offset()));

        // Advance Ken Burns + auto-slideshow timers when not paused and not swiping.
        let effective_paused = paused
            || overlay_mode != OverlayMode::Hidden
            || surface.is_none()
            || carousel_offset.is_some();
        if !effective_paused {
            if let Some(slide) = current.as_mut() {
                slide.elapsed += dt;
            }
            if let Some(prev) = outgoing.as_mut() {
                prev.elapsed += dt;
                fade_elapsed += dt;
                if fade_elapsed >= cfg.transition_secs {
                    if let (Some(old), Some(g)) = (outgoing.take(), gl.as_ref()) {
                        old.destroy(g);
                    }
                }
            }
            // Auto-advance via smooth move-fade when slide duration elapses.
            if outgoing.is_none()
                && next_slide.is_some()
                && current
                    .as_ref()
                    .is_some_and(|s| s.elapsed >= cfg.slide_secs)
            {
                if let Some(g) = gl.as_ref() {
                    if let Some(old_prev) = prev_slide.take() {
                        old_prev.destroy(g);
                    }
                    outgoing = current.take();
                    current = next_slide.take();
                    if let Some(s) = current.as_mut() {
                        s.elapsed = 0.0;
                    }
                    fade_elapsed = 0.0;
                    pending_next = None;
                    pending_prev = None;
                    queue.advance_index();
                }
            }
        }

        // Render frame if EGL surface is active.
        if let (Some(surf), Some(renderer), Some(painter)) =
            (surface, slide_renderer.as_ref(), egui_painter.as_mut())
        {
            if let Some(offset_px) = carousel_offset {
                renderer.draw_carousel(
                    width,
                    height,
                    prev_slide.as_ref(),
                    current.as_ref(),
                    next_slide.as_ref(),
                    offset_px,
                    cfg.slide_secs + cfg.transition_secs,
                    cfg.fit_mode,
                );
            } else {
                let fade_alpha = if outgoing.is_some() {
                    (fade_elapsed / cfg.transition_secs.max(0.1)).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                renderer.draw(
                    width,
                    height,
                    outgoing.as_ref(),
                    current.as_ref(),
                    fade_alpha,
                    cfg.slide_secs + cfg.transition_secs,
                    cfg.fit_mode,
                );
            }

            let net_snap = net_services.snapshot();

            // Composite the 1.5x background-inverting clock over the photo when Invert style is selected.
            let show_clock = overlay_mode == OverlayMode::Hidden
                && !modal_open
                && (cfg.display_mode == DisplayMode::PhotoAndTime
                    || (cfg.display_mode == DisplayMode::Widgets && cfg.widgets.clock));
            let default_clock_y =
                if cfg.display_mode == DisplayMode::Widgets && cfg.widgets.top_bar {
                    108.0
                } else {
                    32.0
                };
            let (clock_x, clock_y) = cfg
                .widget_positions
                .get("clock")
                .map(|p| (p[0], p[1]))
                .unwrap_or((LEFT_MARGIN, default_clock_y));
            if show_clock && cfg.clock_style == ClockStyle::Invert {
                if let Some(cp) = clock_painter.as_mut() {
                    let clock_input = egui::RawInput {
                        time: Some(start_time.elapsed().as_secs_f64()),
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::pos2(0.0, 0.0),
                            egui::vec2(CLOCK_FBO_W as f32, CLOCK_FBO_H as f32),
                        )),
                        ..Default::default()
                    };
                    let clock_out = clock_ctx.run(clock_input, |ctx| {
                        draw_inverted_clock(ctx, cfg.tz_offset_hours, cfg.clock_24h, &net_snap);
                    });
                    let clock_prims = clock_ctx.tessellate(clock_out.shapes, 1.0);
                    for (id, delta) in &clock_out.textures_delta.set {
                        cp.set_texture(*id, delta);
                    }
                    renderer.begin_clock_fbo();
                    cp.paint_primitives([CLOCK_FBO_W, CLOCK_FBO_H], 1.0, &clock_prims);
                    renderer.composite_clock_inverted(width, height, clock_x, clock_y);
                    for id in &clock_out.textures_delta.free {
                        cp.free_texture(*id);
                    }
                }
            }

            // Expire 1-second translucent HUD toast (Pause/Play feedback).
            if hud_toast
                .as_ref()
                .is_some_and(|(_, t)| t.elapsed() >= Duration::from_secs(1))
            {
                hud_toast = None;
            }

            // Render standard egui overlay (widgets, single-line pause HUD, quick menu, settings).
            let need_ui = cfg.display_mode == DisplayMode::Widgets
                || cfg.display_mode == DisplayMode::PhotoAndTime
                || modal_open
                || quickshare_converting.is_some()
                || hud_toast.is_some()
                || overlay_mode != OverlayMode::Hidden
                || hold.progress() > 0.0
                || queue.is_empty();
            let mut ui_action = UiAction::None;
            let mut widget_action = WidgetAction::None;
            let mut pointer_over_widget = false;

            if need_ui {
                raw_input.time = Some(start_time.elapsed().as_secs_f64());
                raw_input.screen_rect = Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(width as f32, height as f32),
                ));
                let curr_name = current
                    .as_ref()
                    .map(|s| s.name.as_str())
                    .unwrap_or("Loading...");
                let curr_date = current.as_ref().and_then(|s| s.taken_date);
                let curr_camera = current.as_ref().and_then(|s| s.camera_model.as_deref());
                let radio_snap = radio.status();
                let weather_loc = net_snap
                    .weather
                    .as_ref()
                    .map(|w| w.location_name.as_str())
                    .unwrap_or("");
                let local_ip_str = mdns::local_ipv4()
                    .map(|ip| ip.to_string())
                    .unwrap_or_else(|| "Not connected".to_owned());
                let status = StatusSnapshot {
                    current_name: curr_name,
                    photo_count: queue.len(),
                    paused,
                    weather_location: weather_loc,
                    local_ip: &local_ip_str,
                    last_error: last_error.as_deref(),
                };
                let web_url_opt = if cfg.web_server_enabled {
                    mdns::local_ipv4().map(|ip| format!("http://{ip}:{}", cfg.web_port))
                } else {
                    None
                };
                let full_output = egui_ctx.run(raw_input.take(), |ctx| {
                    if show_clock && cfg.clock_style != ClockStyle::Invert {
                        draw_styled_clock(
                            ctx,
                            egui::pos2(clock_x, clock_y),
                            cfg.tz_offset_hours,
                            cfg.clock_24h,
                            cfg.clock_shadow,
                            cfg.clock_style,
                            &net_snap,
                        );
                    }
                    if overlay_mode == OverlayMode::Hidden
                        && (cfg.display_mode == DisplayMode::Widgets
                            || cfg.display_mode == DisplayMode::PhotoAndTime
                            || pending_pair.is_some()
                            || pending_quickshare.is_some()
                            || quickshare_converting.is_some())
                    {
                        widget_action = widget_state.draw(
                            ctx,
                            dt,
                            cfg.display_mode,
                            &cfg.widgets,
                            cfg.tz_offset_hours,
                            &net_snap,
                            &radio_snap,
                            curr_name,
                            curr_date,
                            curr_camera,
                            queue.len(),
                            paused,
                            &cfg.tv_ip,
                            &mut cfg.widget_positions,
                            web_url_opt.as_deref(),
                            pending_pair.as_ref(),
                            pending_quickshare.as_ref(),
                            quickshare_converting.as_ref(),
                        );
                    }
                    if overlay_mode == OverlayMode::Hidden {
                        if let Some((ref label, started)) = hud_toast {
                            let frac = 1.0 - (started.elapsed().as_secs_f32()).clamp(0.0, 1.0);
                            let bg_a = (155.0 * frac) as u8;
                            let fg_a = (245.0 * frac) as u8;
                            egui::Area::new(egui::Id::new("hud_toast"))
                                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                                .constrain(false)
                                .interactable(false)
                                .show(ctx, |ui| {
                                    egui::Frame::none()
                                        .fill(egui::Color32::from_rgba_unmultiplied(
                                            10, 15, 25, bg_a,
                                        ))
                                        .rounding(egui::Rounding::same(22.0))
                                        .inner_margin(egui::Margin::symmetric(36.0, 20.0))
                                        .show(ui, |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(label)
                                                        .size(42.0)
                                                        .strong()
                                                        .color(
                                                            egui::Color32::from_rgba_unmultiplied(
                                                                255, 255, 255, fg_a,
                                                            ),
                                                        ),
                                                )
                                                .wrap_mode(egui::TextWrapMode::Extend),
                                            );
                                        });
                                });
                        }
                    }
                    ui_action = draw_overlay(
                        ctx,
                        &mut overlay_mode,
                        &mut draft_cfg,
                        &cfg,
                        &mut ui_state,
                        &hold,
                        &status,
                    );
                    pointer_over_widget = ctx.is_pointer_over_area();
                });
                let primitives = egui_ctx.tessellate(full_output.shapes, 1.0);
                for (id, delta) in &full_output.textures_delta.set {
                    painter.set_texture(*id, delta);
                }
                painter.paint_primitives([width as u32, height as u32], 1.0, &primitives);
                for id in &full_output.textures_delta.free {
                    painter.free_texture(*id);
                }
            } else {
                raw_input.events.clear();
            }

            let _ = egl.swap_buffers(display, surf);

            // Sync full-volume AAudio timer alarm ringer with timer alert state.
            if widget_state.is_timer_alarming() {
                alarm_ringer.start();
            } else {
                alarm_ringer.stop();
            }

            // Translate ambient widget clicks into standard UI actions.
            if ui_action == UiAction::None {
                match widget_action {
                    WidgetAction::None => {}
                    WidgetAction::OpenConfig => {
                        draft_cfg = cfg.clone();
                        overlay_mode = OverlayMode::Config;
                    }
                    WidgetAction::OpenMenu => {
                        overlay_mode = OverlayMode::Menu;
                    }
                    WidgetAction::TogglePhotoOnly => {
                        let next_mode = if cfg.display_mode == DisplayMode::PhotoOnly {
                            DisplayMode::Widgets
                        } else {
                            DisplayMode::PhotoOnly
                        };
                        ui_action = UiAction::SetDisplayMode(next_mode);
                    }
                    WidgetAction::TogglePause => {
                        ui_action = UiAction::TogglePause;
                    }
                    WidgetAction::PrevPhoto => {
                        ui_action = UiAction::PrevPhoto;
                    }
                    WidgetAction::NextPhoto => {
                        ui_action = UiAction::NextPhoto;
                    }
                    WidgetAction::RadioToggle => {
                        radio.toggle();
                    }
                    WidgetAction::RadioPrev => {
                        radio.prev_station();
                    }
                    WidgetAction::RadioNext => {
                        radio.next_station();
                    }
                    WidgetAction::RadioVolUp => {
                        radio.volume_up();
                    }
                    WidgetAction::RadioVolDown => {
                        radio.volume_down();
                    }
                    WidgetAction::WidgetMoved => {
                        cfg.save(&config_dir);
                    }
                    WidgetAction::DenyPair => {
                        web_server.clear_pending_pair();
                    }
                    WidgetAction::AcceptQuickShare(ref id) => {
                        quickshare.respond(id.clone(), true);
                    }
                    WidgetAction::RejectQuickShare(ref id) => {
                        quickshare.respond(id.clone(), false);
                    }
                }
            }

            // Translate card-swipe and quick-tap gestures (no toast overlay on swipe).
            let stride_px = width.max(1) as f32 + CARD_GAP_PX;
            if ui_action == UiAction::None && widget_action == WidgetAction::None {
                if let Some(gev) = pending_gesture {
                    match gev {
                        GestureEvent::SwipeLeft(dx) => {
                            alog("Gesture: SwipeLeft -> Card Next");
                            if next_slide.is_some() {
                                swipe_anim = Some(SwipeAnim {
                                    start_px: dx,
                                    target_px: -stride_px,
                                    elapsed: 0.0,
                                    duration: SWIPE_ANIM_SECS,
                                    commit: SwipeCommit::Next,
                                });
                            } else {
                                ui_action = UiAction::NextPhoto;
                            }
                        }
                        GestureEvent::SwipeRight(dx) => {
                            alog("Gesture: SwipeRight -> Card Prev");
                            if prev_slide.is_some() {
                                swipe_anim = Some(SwipeAnim {
                                    start_px: dx,
                                    target_px: stride_px,
                                    elapsed: 0.0,
                                    duration: SWIPE_ANIM_SECS,
                                    commit: SwipeCommit::Prev,
                                });
                            } else {
                                ui_action = UiAction::PrevPhoto;
                            }
                        }
                        GestureEvent::SwipeSpringBack(dx) => {
                            swipe_anim = Some(SwipeAnim {
                                start_px: dx,
                                target_px: 0.0,
                                elapsed: 0.0,
                                duration: 0.18,
                                commit: SwipeCommit::None,
                            });
                        }
                        GestureEvent::Tap if !pointer_over_widget => {
                            paused = !paused;
                            let lbl = if paused {
                                format!("{}  Paused", icons::PAUSE)
                            } else {
                                format!("{}  Playing", icons::PLAY)
                            };
                            hud_toast = Some((lbl, Instant::now()));
                        }
                        GestureEvent::Tap => {}
                    }
                }
            }

            // Handle any UI action requested during this frame.
            match ui_action {
                UiAction::None | UiAction::Resume => {}
                UiAction::TogglePause => paused = !paused,
                UiAction::SetDisplayMode(dm) => {
                    cfg.display_mode = dm;
                    cfg.save(&config_dir);
                }
                UiAction::SetBrightness(val) => {
                    cfg.brightness = val;
                    set_screen_brightness_async(val);
                }
                UiAction::LookupZip(zip) => {
                    cfg.weather_zip = zip.clone();
                    net_services.lookup_zip_async(zip, Arc::clone(&zip_result_slot));
                }
                UiAction::ApplyBootTheme(theme) => {
                    cfg.boot_theme = theme;
                    cfg.save(&config_dir);
                    apply_boot_theme_async(theme);
                    hud_toast = Some((
                        format!("{}  Boot: {}", icons::THEME, theme.label()),
                        Instant::now(),
                    ));
                }
                UiAction::SetAdbDebug(enabled) => {
                    cfg.adb_debug_enabled = enabled;
                    cfg.save(&config_dir);
                    mdns.set_enabled(enabled);
                    set_adb_debug_async(enabled);
                }
                UiAction::SetWebServer(enabled, password) => {
                    cfg.web_server_enabled = enabled;
                    cfg.web_password = password;
                    cfg.save(&config_dir);
                    web_server.update(
                        cfg.web_server_enabled,
                        &cfg.photo_dir,
                        &cfg.web_password,
                        &cfg.authorized_users,
                    );
                }
                UiAction::RevokeUser(tok) => {
                    cfg.authorized_users.retain(|u| u.token != tok);
                    draft_cfg.authorized_users = cfg.authorized_users.clone();
                    cfg.save(&config_dir);
                    web_server.update(
                        cfg.web_server_enabled,
                        &cfg.photo_dir,
                        &cfg.web_password,
                        &cfg.authorized_users,
                    );
                }
                UiAction::SetQuickShare(enabled, auto_accept) => {
                    cfg.quickshare_enabled = enabled;
                    cfg.quickshare_auto_accept = auto_accept;
                    cfg.save(&config_dir);
                    mdns.set_slug(cfg.mdns_slug());
                    quickshare.update(
                        cfg.quickshare_enabled,
                        cfg.quickshare_auto_accept,
                        &cfg.quickshare_name,
                        &cfg.photo_dir,
                    );
                }
                UiAction::ResetWidgetLayout => {
                    cfg.widget_positions.clear();
                    draft_cfg.widget_positions.clear();
                    cfg.save(&config_dir);
                }
                UiAction::HideCurrentPhoto => {
                    if let Some(slide) = current.take() {
                        let name = slide.name.clone();
                        if let Some(g) = gl.as_ref() {
                            slide.destroy(g);
                        }
                        if !cfg.hidden_photos.iter().any(|h| h == &name) {
                            cfg.hidden_photos.push(name.clone());
                            cfg.save(&config_dir);
                        }
                        queue.remove_by_name(&name);
                        alog(&format!("Hidden photo from rotation: {name}"));
                    }
                    if let Some(g) = gl.as_ref() {
                        if let Some(old) = outgoing.take() {
                            old.destroy(g);
                        }
                        if let Some(old) = prev_slide.take() {
                            old.destroy(g);
                        }
                    }
                    current = next_slide.take();
                    pending_curr = None;
                    pending_next = None;
                    pending_prev = None;
                }
                UiAction::DeleteCurrentPhoto => {
                    if let Some(slide) = current.take() {
                        let name = slide.name.clone();
                        if let Some(g) = gl.as_ref() {
                            slide.destroy(g);
                        }
                        let ok = queue.delete_by_name(&name);
                        alog(&format!("Deleted photo from storage ({ok}): {name}"));
                    }
                    if let Some(g) = gl.as_ref() {
                        if let Some(old) = outgoing.take() {
                            old.destroy(g);
                        }
                        if let Some(old) = prev_slide.take() {
                            old.destroy(g);
                        }
                    }
                    current = next_slide.take();
                    pending_curr = None;
                    pending_next = None;
                    pending_prev = None;
                }
                UiAction::RestoreHidden => {
                    cfg.hidden_photos.clear();
                    draft_cfg.hidden_photos.clear();
                    cfg.save(&config_dir);
                    if let Some(g) = gl.as_ref() {
                        if let Some(s) = prev_slide.take() {
                            s.destroy(g);
                        }
                        if let Some(s) = next_slide.take() {
                            s.destroy(g);
                        }
                    }
                    pending_next = None;
                    pending_prev = None;
                    queue.rescan(&cfg.photo_dir, cfg.order, &cfg.hidden_photos);
                }
                UiAction::NextPhoto => {
                    alog("UiAction::NextPhoto");
                    if next_slide.is_some() {
                        swipe_anim = Some(SwipeAnim {
                            start_px: 0.0,
                            target_px: -stride_px,
                            elapsed: 0.0,
                            duration: SWIPE_ANIM_SECS,
                            commit: SwipeCommit::Next,
                        });
                    } else if queue.len() > 1 {
                        if let Some(g) = gl.as_ref() {
                            if let Some(s) = outgoing.take() {
                                s.destroy(g);
                            }
                            if let Some(s) = prev_slide.take() {
                                s.destroy(g);
                            }
                        }
                        pending_curr = None;
                        pending_next = None;
                        pending_prev = None;
                        need_curr_reload = true;
                        queue.advance_index();
                    }
                }
                UiAction::PrevPhoto => {
                    alog("UiAction::PrevPhoto");
                    if prev_slide.is_some() {
                        swipe_anim = Some(SwipeAnim {
                            start_px: 0.0,
                            target_px: stride_px,
                            elapsed: 0.0,
                            duration: SWIPE_ANIM_SECS,
                            commit: SwipeCommit::Prev,
                        });
                    } else if queue.len() > 1 {
                        if let Some(g) = gl.as_ref() {
                            if let Some(s) = outgoing.take() {
                                s.destroy(g);
                            }
                            if let Some(s) = next_slide.take() {
                                s.destroy(g);
                            }
                        }
                        pending_curr = None;
                        pending_next = None;
                        pending_prev = None;
                        need_curr_reload = true;
                        queue.retreat_index();
                    }
                }
                UiAction::ApplyConfig(new_cfg) => {
                    let need_rescan =
                        new_cfg.photo_dir != cfg.photo_dir || new_cfg.order != cfg.order;
                    net_services.set_coords(new_cfg.weather_lat, new_cfg.weather_lon);
                    cfg = new_cfg;
                    cfg.save(&config_dir);
                    web_server.update(
                        cfg.web_server_enabled,
                        &cfg.photo_dir,
                        &cfg.web_password,
                        &cfg.authorized_users,
                    );
                    mdns.set_slug(cfg.mdns_slug());
                    quickshare.update(
                        cfg.quickshare_enabled,
                        cfg.quickshare_auto_accept,
                        &cfg.quickshare_name,
                        &cfg.photo_dir,
                    );
                    if need_rescan {
                        if let Some(g) = gl.as_ref() {
                            if let Some(s) = prev_slide.take() {
                                s.destroy(g);
                            }
                            if let Some(s) = current.take() {
                                s.destroy(g);
                            }
                            if let Some(s) = next_slide.take() {
                                s.destroy(g);
                            }
                            if let Some(s) = outgoing.take() {
                                s.destroy(g);
                            }
                        }
                        pending_prev = None;
                        pending_curr = None;
                        pending_next = None;
                        widget_state.set_photo_dir(&cfg.photo_dir);
                        queue.rescan(&cfg.photo_dir, cfg.order, &cfg.hidden_photos);
                    }
                }
                UiAction::Rescan => {
                    if let Some(g) = gl.as_ref() {
                        if let Some(s) = prev_slide.take() {
                            s.destroy(g);
                        }
                        if let Some(s) = current.take() {
                            s.destroy(g);
                        }
                        if let Some(s) = next_slide.take() {
                            s.destroy(g);
                        }
                        if let Some(s) = outgoing.take() {
                            s.destroy(g);
                        }
                    }
                    pending_prev = None;
                    pending_curr = None;
                    pending_next = None;
                    queue.rescan(&cfg.photo_dir, cfg.order, &cfg.hidden_photos);
                }
                UiAction::Quit => {
                    radio.stop();
                    alarm_ringer.stop();
                    cfg.save(&config_dir);
                    should_quit = true;
                }
            }
        }

        let elapsed_frame = now.elapsed();
        if elapsed_frame < FRAME_INTERVAL {
            std::thread::sleep(FRAME_INTERVAL - elapsed_frame);
        }
    }

    alog("FrameViewer exiting cleanly");
    set_launcher_overlay_visible(true);
    if surface.is_some() {
        if let Some(g) = gl.as_ref() {
            if let Some(s) = outgoing.take() {
                s.destroy(g);
            }
            if let Some(s) = prev_slide.take() {
                s.destroy(g);
            }
            if let Some(s) = current.take() {
                s.destroy(g);
            }
            if let Some(s) = next_slide.take() {
                s.destroy(g);
            }
        }
    }
    if let Some(s) = surface.take() {
        let _ = egl.make_current(display, None, None, None);
        let _ = egl.destroy_surface(display, s);
    }
    std::process::exit(0);
}
