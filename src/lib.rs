// Rust guideline compliant 2026-02-21

//! Fullscreen Rust picture frame for Android with Ken Burns move-fade transitions,
//! interactive card-view horizontal swiping, background-inverting clock, and press-and-hold UI.

mod calendar_ui;
mod config;
mod frame_loop;
mod frame_state;
mod gfx;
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
use crate::frame_state::{SwipeAnim, SwipeCommit};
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

    let mut st = frame_state::FrameState::new(&config_dir);

    let mut gfx = gfx::Gfx::new();
    let mut surface: Option<egl::Surface> = None;

    // Kept across iterations so the post-loop cleanup below can destroy GPU
    // textures even when the loop ends via break (UiAction::Quit).
    let mut exit_outgoing: Option<Slide> = None;
    let mut exit_prev: Option<Slide> = None;
    let mut exit_curr: Option<Slide> = None;
    let mut exit_next: Option<Slide> = None;

    // Region C/D logic lives in FrameState::draw_frame / after_frame
    // (src/frame_loop.rs); the loop below only does Android window/poll
    // handling (A), touch drain (B), the EGL swap, and cleanup.
    while !st.should_quit {
        let now = Instant::now();
        let dt = (now - st.last_tick).as_secs_f32().min(0.1);
        st.last_tick = now;

        let poll_timeout = if surface.is_some() {
            Some(Duration::ZERO)
        } else {
            Some(Duration::from_millis(50))
        };

        app.poll_events(poll_timeout, |poll_event| match poll_event {
            PollEvent::Main(MainEvent::InitWindow { .. } | MainEvent::Resume { .. }) => {
                set_launcher_overlay_visible(false);
                if let Some(native_win) = app.native_window() {
                    gfx.width = native_win.width();
                    gfx.height = native_win.height();
                    alog(&format!("Window ready: {}x{}", gfx.width, gfx.height));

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
                                    if gfx.gl.is_none() {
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
                                            Ok(r) => gfx.slide_renderer = Some(r),
                                            Err(e) => alog(&format!("SlideRenderer error: {e:#}")),
                                        }
                                        match egui_glow::Painter::new(
                                            Arc::clone(&glow_ctx),
                                            "",
                                            Some(egui_glow::ShaderVersion::Es100),
                                            false,
                                        ) {
                                            Ok(p) => gfx.egui_painter = Some(p),
                                            Err(e) => alog(&format!("egui_glow error: {e:?}")),
                                        }
                                        match egui_glow::Painter::new(
                                            Arc::clone(&glow_ctx),
                                            "",
                                            Some(egui_glow::ShaderVersion::Es100),
                                            false,
                                        ) {
                                            Ok(p) => gfx.clock_painter = Some(p),
                                            Err(e) => {
                                                alog(&format!("egui_glow(clock) error: {e:?}"))
                                            }
                                        }
                                        gfx.gl = Some(glow_ctx);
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
                    gfx.width = native_win.width();
                    gfx.height = native_win.height();
                }
            }
            PollEvent::Main(MainEvent::Destroy) => {
                st.should_quit = true;
            }
            _ => {}
        });

        let pending_pair = st.web_server.pending_pair();
        let pending_quickshare = st.quickshare.pending();
        let quickshare_converting = st.quickshare.converting();
        let modal_open = st
            .widget_state
            .is_modal_open(pending_pair.is_some(), pending_quickshare.is_some());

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

                    if st.overlay_mode == OverlayMode::Hidden && !modal_open {
                        match action {
                            MotionAction::Down => {
                                st.widget_state.on_touch_down(x, y);
                                if !st.widget_state.is_holding_or_dragging() {
                                    st.hold.on_down(x, y);
                                }
                                if st.cfg.display_mode == DisplayMode::Widgets {
                                    st.raw_input.events.push(egui::Event::PointerMoved(pos));
                                    st.raw_input.events.push(egui::Event::PointerButton {
                                        pos,
                                        button: egui::PointerButton::Primary,
                                        pressed: true,
                                        modifiers: egui::Modifiers::NONE,
                                    });
                                }
                            }
                            MotionAction::Move => {
                                st.widget_state.on_touch_move(x, y);
                                if !st.widget_state.is_holding_or_dragging() {
                                    st.hold.on_move(x, y);
                                } else {
                                    st.hold.cancel();
                                }
                                if st.cfg.display_mode == DisplayMode::Widgets {
                                    st.raw_input.events.push(egui::Event::PointerMoved(pos));
                                }
                            }
                            MotionAction::Up => {
                                let was_widget_drag = st.widget_state.is_holding_or_dragging();
                                st.widget_state.on_touch_up();
                                if !was_widget_drag {
                                    if let Some(gev) = st.hold.on_up(x, y, gfx.width.max(1) as f32) {
                                        pending_gesture = Some(gev);
                                    }
                                } else {
                                    st.hold.cancel();
                                }
                                if st.cfg.display_mode == DisplayMode::Widgets {
                                    st.raw_input.events.push(egui::Event::PointerMoved(pos));
                                    st.raw_input.events.push(egui::Event::PointerButton {
                                        pos,
                                        button: egui::PointerButton::Primary,
                                        pressed: false,
                                        modifiers: egui::Modifiers::NONE,
                                    });
                                }
                            }
                            MotionAction::Cancel => {
                                st.widget_state.on_touch_up();
                                st.hold.cancel();
                                if st.cfg.display_mode == DisplayMode::Widgets {
                                    st.raw_input.events.push(egui::Event::PointerButton {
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
                        st.hold.cancel();
                        // 2-finger pinch-to-zoom for the fullscreen GOES East satellite inspector.
                        let pinch_active = st.widget_state.is_goes_inspector_open()
                            && me.pointer_count() >= 2;
                        if pinch_active {
                            let p0 = me.pointer_at_index(0);
                            let p1 = me.pointer_at_index(1);
                            let dist = ((p1.x() - p0.x()).hypot(p1.y() - p0.y())).max(1.0);
                            match action {
                                MotionAction::PointerDown => {
                                    st.prev_pinch_dist = Some(dist);
                                    // End any single-finger drag in egui so pan doesn't jump.
                                    st.raw_input.events.push(egui::Event::PointerButton {
                                        pos,
                                        button: egui::PointerButton::Primary,
                                        pressed: false,
                                        modifiers: egui::Modifiers::NONE,
                                    });
                                }
                                MotionAction::Move => {
                                    if let Some(prev) = st.prev_pinch_dist {
                                        if prev > 10.0 {
                                            let factor = (dist / prev).clamp(0.85, 1.18);
                                            st.widget_state.apply_goes_pinch(factor);
                                        }
                                    }
                                    st.prev_pinch_dist = Some(dist);
                                }
                                MotionAction::PointerUp
                                | MotionAction::Up
                                | MotionAction::Cancel => {
                                    st.prev_pinch_dist = None;
                                }
                                _ => {}
                            }
                        } else {
                            if me.pointer_count() < 2 {
                                st.prev_pinch_dist = None;
                            }
                            match action {
                                MotionAction::Down => {
                                    st.raw_input.events.push(egui::Event::PointerMoved(pos));
                                    st.raw_input.events.push(egui::Event::PointerButton {
                                        pos,
                                        button: egui::PointerButton::Primary,
                                        pressed: true,
                                        modifiers: egui::Modifiers::NONE,
                                    });
                                }
                                MotionAction::Move => {
                                    st.raw_input.events.push(egui::Event::PointerMoved(pos));
                                }
                                MotionAction::Up | MotionAction::Cancel => {
                                    st.raw_input.events.push(egui::Event::PointerMoved(pos));
                                    st.raw_input.events.push(egui::Event::PointerButton {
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

        if st.overlay_mode == OverlayMode::Hidden
            && !modal_open
            && !st.widget_state.is_holding_or_dragging()
            && st.hold.poll_triggered()
        {
            st.overlay_mode = OverlayMode::Menu;
            st.hold.cancel();
        }

        // Poll events from the embedded LAN Web Portal (photo uploads, events, authorized users).
        while let Some(ev) = st.web_server.try_recv() {
            match ev {
                webserver::WebEvent::ShowPhoto(path) => {
                    alog(&format!("Web upload -> showing immediately: {}", path.display()));
                    st.queue.insert_and_select(path);
                    st.pending_curr = None;
                    st.pending_next = None;
                    st.pending_prev = None;
                    if surface.is_some() {
                        if let Some(g) = gfx.gl.as_ref() {
                            if let Some(s) = st.next_slide.take() {
                                s.destroy(g);
                            }
                            if let Some(s) = st.prev_slide.take() {
                                s.destroy(g);
                            }
                        }
                    }
                    st.need_curr_reload = true;
                }
                webserver::WebEvent::UpdateEvents(items) => {
                    alog(&format!("Web portal updated calendar events ({} items)", items.len()));
                    st.widget_state.set_upcoming_events(items);
                }
                webserver::WebEvent::UsersChanged(users) => {
                    alog(&format!("Web portal authorized users updated ({})", users.len()));
                    st.cfg.authorized_users = users.clone();
                    st.draft_cfg.authorized_users = users;
                    st.cfg.save(&config_dir);
                }
            }
        }

        // Poll events from the embedded Android Quick Share receiver.
        while let Some(ev) = st.quickshare.try_recv() {
            match ev {
                quickshare::QuickShareEvent::PhotoReceived(path) => {
                    alog(&format!(
                        "Quick Share -> showing immediately: {}",
                        path.display()
                    ));
                    st.queue.insert_and_select(path);
                    st.pending_curr = None;
                    st.pending_next = None;
                    st.pending_prev = None;
                    if surface.is_some() {
                        if let Some(g) = gfx.gl.as_ref() {
                            if let Some(s) = st.outgoing.take() {
                                s.destroy(g);
                            }
                            if let Some(s) = st.next_slide.take() {
                                s.destroy(g);
                            }
                            if let Some(s) = st.prev_slide.take() {
                                s.destroy(g);
                            }
                        }
                    }
                    if let Some(s) = st.current.as_mut() {
                        s.elapsed = 0.0;
                    }
                    st.swipe_anim = None;
                    st.fade_elapsed = 0.0;
                    st.need_curr_reload = true;
                    st.hud_toast = Some(("Quick Share Received".to_owned(), Instant::now()));
                }
                quickshare::QuickShareEvent::CalendarUpdated { added, events } => {
                    alog(&format!("Quick Share imported {added} calendar event(s)"));
                    let first_ev = events.first().cloned();
                    st.widget_state.set_upcoming_events(events);
                    if added > 0 {
                        if let Some(ev) = first_ev {
                            let snap = st.net_services.snapshot();
                            st.widget_state.open_calendar_to_event(
                                &ev.when,
                                Some(ev.title),
                                st.cfg.tz_offset_hours,
                                &snap,
                            );
                        }
                    }
                    st.hud_toast = Some((
                        format!("Calendar +{added} event(s)"),
                        Instant::now(),
                    ));
                }
            }
        }

        // Poll completed async ZIP lookup result.
        if let Ok(mut slot) = st.zip_result_slot.lock() {
            if let Some(z) = slot.take() {
                st.ui_state.zip_status = z.label.clone();
                if z.ok {
                    st.cfg.weather_lat = z.lat;
                    st.cfg.weather_lon = z.lon;
                    st.cfg.tz_offset_hours = z.tz_offset;
                    st.draft_cfg.weather_lat = z.lat;
                    st.draft_cfg.weather_lon = z.lon;
                    st.draft_cfg.tz_offset_hours = z.tz_offset;
                    st.cfg.save(&config_dir);
                }
            }
        }

        // Collect completed background decodes into their respective slots.
        if let Some((slot, decoded_res)) = st.queue.try_recv() {
            match decoded_res {
                Ok(decoded) => {
                    st.last_error = None;
                    match slot {
                        DecodeSlot::Current => st.pending_curr = Some(decoded),
                        DecodeSlot::Next => st.pending_next = Some(decoded),
                        DecodeSlot::Prev => st.pending_prev = Some(decoded),
                    }
                }
                Err(err) => {
                    alog(&format!("Decode error ({slot:?}, skipping): {err}"));
                    st.last_error = Some(err);
                    if slot == DecodeSlot::Current && st.queue.len() > 1 {
                        st.queue.advance_index();
                    }
                }
            }
        }

        // Upload any pending decoded photos to GL textures ONLY while EGL surface is bound.
        if surface.is_some() {
            if let Some(g) = gfx.gl.as_ref() {
                if let Some(decoded) = st.pending_curr.take() {
                    match Slide::from_decoded(g, decoded, st.cfg.motion) {
                        Ok(s) => {
                            if let Some(old) = st.current.replace(s) {
                                old.destroy(g);
                            }
                            st.need_curr_reload = false;
                        }
                        Err(e) => alog(&format!("Texture upload (curr) error: {e:#}")),
                    }
                }
                if let Some(decoded) = st.pending_next.take() {
                    match Slide::from_decoded(g, decoded, st.cfg.motion) {
                        Ok(s) => {
                            if let Some(old) = st.next_slide.replace(s) {
                                old.destroy(g);
                            }
                        }
                        Err(e) => alog(&format!("Texture upload (next) error: {e:#}")),
                    }
                }
                if let Some(decoded) = st.pending_prev.take() {
                    match Slide::from_decoded(g, decoded, st.cfg.motion) {
                        Ok(s) => {
                            if let Some(old) = st.prev_slide.replace(s) {
                                old.destroy(g);
                            }
                        }
                        Err(e) => alog(&format!("Texture upload (prev) error: {e:#}")),
                    }
                }
            }
        }

        // Keep prev, st.current, and next slots continuously pre-decoded in the background.
        if !st.queue.is_decoding() && !st.queue.is_empty() {
            if (st.current.is_none() || st.need_curr_reload) && st.pending_curr.is_none() {
                st.queue.request_slot(DecodeSlot::Current);
            } else if st.queue.len() > 1 && st.next_slide.is_none() && st.pending_next.is_none() {
                st.queue.request_slot(DecodeSlot::Next);
            } else if st.queue.len() > 1 && st.prev_slide.is_none() && st.pending_prev.is_none() {
                st.queue.request_slot(DecodeSlot::Prev);
            }
        }

        // Advance active card-swipe animation (always animates, even while st.paused or in menu).
        let live_drag = st.hold.live_drag_dx();
        if live_drag.is_some() {
            st.swipe_anim = None;
            if let (Some(old), Some(g)) = (st.outgoing.take(), gfx.gl.as_ref()) {
                if surface.is_some() {
                    old.destroy(g);
                }
            }
        } else if let Some(mut anim) = st.swipe_anim {
            anim.elapsed += dt;
            if anim.is_done() {
                st.swipe_anim = None;
                if surface.is_some() {
                    if let Some(g) = gfx.gl.as_ref() {
                        match anim.commit {
                            SwipeCommit::Next => {
                                if let Some(old_out) = st.outgoing.take() {
                                    old_out.destroy(g);
                                }
                                if let Some(old_prev) = st.prev_slide.take() {
                                    old_prev.destroy(g);
                                }
                                if let Some(mut curr) = st.current.take() {
                                    curr.elapsed = 0.0;
                                    st.prev_slide = Some(curr);
                                }
                                st.current = st.next_slide.take();
                                if let Some(s) = st.current.as_mut() {
                                    s.elapsed = 0.0;
                                }
                                st.pending_next = None;
                                st.queue.advance_index();
                            }
                            SwipeCommit::Prev => {
                                if let Some(old_out) = st.outgoing.take() {
                                    old_out.destroy(g);
                                }
                                if let Some(old_next) = st.next_slide.take() {
                                    old_next.destroy(g);
                                }
                                if let Some(mut curr) = st.current.take() {
                                    curr.elapsed = 0.0;
                                    st.next_slide = Some(curr);
                                }
                                st.current = st.prev_slide.take();
                                if let Some(s) = st.current.as_mut() {
                                    s.elapsed = 0.0;
                                }
                                st.pending_prev = None;
                                st.queue.retreat_index();
                            }
                            SwipeCommit::None => {}
                        }
                    }
                }
            } else {
                st.swipe_anim = Some(anim);
            }
        }

        let carousel_offset: Option<f32> = live_drag.or_else(|| st.swipe_anim.map(|a| a.current_offset()));

        // Advance Ken Burns + auto-slideshow timers when not st.paused and not swiping.
        let effective_paused = st.paused
            || st.overlay_mode != OverlayMode::Hidden
            || surface.is_none()
            || carousel_offset.is_some();
        if !effective_paused {
            if let Some(slide) = st.current.as_mut() {
                slide.elapsed += dt;
            }
            if let Some(prev) = st.outgoing.as_mut() {
                prev.elapsed += dt;
                st.fade_elapsed += dt;
                if st.fade_elapsed >= st.cfg.transition_secs {
                    if let (Some(old), Some(g)) = (st.outgoing.take(), gfx.gl.as_ref()) {
                        old.destroy(g);
                    }
                }
            }
            // Auto-advance via smooth move-fade when slide duration elapses.
            if st.outgoing.is_none()
                && st.next_slide.is_some()
                && st.current
                    .as_ref()
                    .is_some_and(|s| s.elapsed >= st.cfg.slide_secs)
            {
                if let Some(g) = gfx.gl.as_ref() {
                    if let Some(old_prev) = st.prev_slide.take() {
                        old_prev.destroy(g);
                    }
                    st.outgoing = st.current.take();
                    st.current = st.next_slide.take();
                    if let Some(s) = st.current.as_mut() {
                        s.elapsed = 0.0;
                    }
                    st.fade_elapsed = 0.0;
                    st.pending_next = None;
                    st.pending_prev = None;
                    st.queue.advance_index();
                }
            }
        }

        // Render frame if EGL surface is active (region C in frame_loop.rs).
        if surface.is_some() && gfx.slide_renderer.is_some() && gfx.egui_painter.is_some() {
            let net_snap = st.net_services.snapshot();
            let inputs = frame_loop::FrameInputs {
                pending_gesture: pending_gesture.take(),
                modal_open,
                pending_pair: pending_pair.clone(),
                pending_quickshare: pending_quickshare.clone(),
                quickshare_converting: quickshare_converting.clone(),
                dt,
            };
            let ui_action =
                st.draw_frame(&mut gfx, &config_dir, &net_snap, &inputs, carousel_offset);

            let _ = egl.swap_buffers(display, surface.unwrap());

            // Sync full-volume AAudio timer alarm ringer with timer alert state.
            if st.widget_state.is_timer_alarming() {
                st.alarm_ringer.start();
            } else {
                st.alarm_ringer.stop();
            }

            // Region D (tail): translate the UI action and advance state.
            if !st.after_frame(&mut gfx, &config_dir, ui_action.unwrap_or(UiAction::None)) {
                break;
            }
        }

        let elapsed_frame = now.elapsed();
        if elapsed_frame < FRAME_INTERVAL {
            std::thread::sleep(FRAME_INTERVAL - elapsed_frame);
        }

        // Hand the slide slots to the post-loop cleanup bindings.
        exit_outgoing = st.outgoing.take();
        exit_prev = st.prev_slide.take();
        exit_curr = st.current.take();
        exit_next = st.next_slide.take();
    }

    alog("FrameViewer exiting cleanly");
    set_launcher_overlay_visible(true);
    if surface.is_some() {
        if let Some(g) = gfx.gl.as_ref() {
            if let Some(s) = exit_outgoing.take() {
                s.destroy(g);
            }
            if let Some(s) = exit_prev.take() {
                s.destroy(g);
            }
            if let Some(s) = exit_curr.take() {
                s.destroy(g);
            }
            if let Some(s) = exit_next.take() {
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
