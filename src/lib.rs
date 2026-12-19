// Rust guideline compliant 2026-02-21

//! Fullscreen Rust picture frame for Android with Ken Burns move-fade transitions,
//! interactive card-view horizontal swiping, background-inverting clock, and press-and-hold UI.

/// Build version injected by `build.rs`: `yy.mmdd.##` for releases,
/// `yy.mmdd.00-dev` for local builds (see `scripts/version.sh`).
pub const APP_VERSION: &str = env!("PF_VERSION");

#[cfg(all(target_os = "android", feature = "kitkat"))]
mod kitkat_compat;
#[cfg(any(test, all(target_os = "android", feature = "kitkat")))]
mod kitkat_updater;

mod calendar_dates;
mod calendar_ui;
mod config;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
mod docs;
mod frame_loop;
mod frame_pre;
mod frame_state;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
mod gdrive;
mod gfx;
mod icons;
#[cfg(all(feature = "linux", not(target_os = "android")))]
mod linux_main;
#[cfg(all(feature = "linux", not(target_os = "android")))]
pub use linux_main::run_linux;
#[cfg(target_arch = "wasm32")]
#[path = "mdns_stub.rs"]
mod mdns;
#[cfg(not(target_arch = "wasm32"))]
mod mdns;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
mod motion_photo;
// On wasm32 the native-only halves of these service modules (ureq/threads/
// AAudio/EXIF fs decoding) are dead until the web fetch/IndexedDB/audio
// seams land (steps 5-7 of docs/porting-plan.md).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
mod net_services;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
mod photos;
mod pointer;
#[cfg(target_arch = "wasm32")]
#[path = "quickshare_stub.rs"]
mod quickshare;
#[cfg(not(target_arch = "wasm32"))]
mod quickshare;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
mod radio;
mod renderer;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
mod techhurts;
mod time;
mod ui;
#[cfg(target_arch = "wasm32")]
#[path = "webserver_stub.rs"]
mod webserver;
#[cfg(not(target_arch = "wasm32"))]
mod webserver;
#[cfg(target_arch = "wasm32")]
mod web_main;
#[cfg(target_arch = "wasm32")]
mod web_photos;
#[cfg(target_arch = "wasm32")]
mod web_storage;
mod widgets;

#[cfg(target_os = "android")]
use std::time::Duration;

#[cfg(target_os = "android")]
use android_activity::input::{InputEvent, MotionAction};
#[cfg(target_os = "android")]
use android_activity::{AndroidApp, InputStatus, MainEvent, PollEvent};
#[cfg(target_os = "android")]
use khronos_egl as egl;

#[cfg(target_os = "android")]
use std::ffi::{CString, c_void};
#[cfg(target_os = "android")]
use std::path::PathBuf;
#[cfg(target_os = "android")]
use std::sync::Arc;
#[cfg(target_os = "android")]
use crate::time::Instant;

#[cfg(target_os = "android")]
use crate::config::BootTheme;
#[cfg(target_os = "android")]
use crate::frame_state::{SwipeAnim, SwipeCommit};
#[cfg(target_os = "android")]
use crate::net_services::{NetServices, ZipLookupResult};
#[cfg(target_os = "android")]
use crate::photos::{DecodeSlot, DecodedPhoto, PhotoQueue};
#[cfg(target_os = "android")]
use crate::radio::{AlarmRinger, RadioPlayer};
#[cfg(target_os = "android")]
use crate::renderer::SlideRenderer;
#[cfg(target_os = "android")]
use crate::ui::{GestureEvent, OverlayMode, UiAction};
#[cfg(target_os = "android")]
use crate::widgets::{WidgetState, WidgetAction};

/// Target frame interval for smooth 60 FPS animations (~16 ms).
#[cfg(target_os = "android")]
const FRAME_INTERVAL: Duration = Duration::from_millis(16);

/// `RTLD_NOW` flag passed to `dlopen` when resolving GLES 2.0 symbols.
#[cfg(target_os = "android")]
const RTLD_NOW: std::os::raw::c_int = 2;

/// Android log priority for INFO messages (`ANDROID_LOG_INFO`).
#[cfg(target_os = "android")]
const ANDROID_LOG_INFO: i32 = 4;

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
pub(crate) fn alog(msg: &str) {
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
pub(crate) fn alog(msg: &str) {
    eprintln!("[FrameViewer] {msg}");
}

/// Minimal `log::Log` bridge forwarding crate logs into Android logcat.
#[cfg(target_os = "android")]
struct AndroidLogger;

#[cfg(target_os = "android")]
impl log::Log for AndroidLogger {
    fn enabled(&self, _metadata: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        alog(&format!("[{}] {}", record.target(), record.args()));
    }

    fn flush(&self) {}
}

#[cfg(target_os = "android")]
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

/// Locates the 512-byte sector offset and sector count of `logo.bmp` inside a Rockchip `RSCE` image.
///
/// Works on both `resource` and `boot` partitions regardless of device eMMC layout.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn find_rsce_logo_sector(data: &[u8]) -> Option<(u64, u64)> {
    const SEC: usize = 512;
    let total_secs = data.len() / SEC;
    for sec in 0..total_secs {
        let base = sec * SEC;
        if &data[base..base + 4] != b"RSCE" {
            continue;
        }
        // Rockchip RSCE header:
        // [0..4] "RSCE", [4..8] versions, [8] header_blks (1), [9] tbl_off_blks (1),
        // [10] entry_blks (1), [11] pad, [12..16] entry_count (u32 LE)
        let tbl_off_secs = data[base + 9] as usize;
        let entry_secs = (data[base + 10] as usize).max(1);
        let entry_count = u32::from_le_bytes([
            data[base + 12],
            data[base + 13],
            data[base + 14],
            data[base + 15],
        ]) as usize;
        if tbl_off_secs == 0 || entry_count == 0 || entry_count > 64 {
            continue;
        }
        for i in 0..entry_count {
            let ebase = base + (tbl_off_secs + i * entry_secs) * SEC;
            if ebase + 268 > data.len() {
                break;
            }
            if &data[ebase..ebase + 4] != b"ENTR" {
                continue;
            }
            let name_bytes = &data[ebase + 4..ebase + 260];
            let nul = name_bytes.iter().position(|&b| b == 0).unwrap_or(name_bytes.len());
            if &name_bytes[..nul] == b"logo.bmp" {
                let rel_sec = u32::from_le_bytes([
                    data[ebase + 260],
                    data[ebase + 261],
                    data[ebase + 262],
                    data[ebase + 263],
                ]) as u64;
                let byte_size = u32::from_le_bytes([
                    data[ebase + 264],
                    data[ebase + 265],
                    data[ebase + 266],
                    data[ebase + 267],
                ]) as u64;
                let max_secs = byte_size.div_ceil(512);
                return Some((sec as u64 + rel_sec, max_secs));
            }
        }
    }
    None
}

/// Applies the selected family boot theme (boot logo, boot animation, launcher branding, and name)
/// from `/sdcard/BootThemes/<slug>/`, dynamically locating `logo.bmp` in `resource` and `boot`.
#[cfg(target_os = "android")]
fn apply_boot_theme_async(theme: BootTheme) {
    let slug = theme.slug();
    let device_name = format!("PictureFrame_{}", theme.label());
    let _ = std::thread::Builder::new()
        .name("boot-theme-apply".to_owned())
        .spawn(move || {
            let logo_path = format!("/sdcard/BootThemes/{slug}/logo_padded.bin");
            let anim_path = format!("/sdcard/BootThemes/{slug}/bootanimation.zip");
            let logo_len = std::fs::metadata(&logo_path).map(|m| m.len()).unwrap_or(0);
            if logo_len == 0 || !std::path::Path::new(&anim_path).is_file() {
                alog(&format!("Boot theme assets missing in /sdcard/BootThemes/{slug}/"));
                return;
            }
            let logo_secs = logo_len.div_ceil(512);

            // Dynamically locate and patch `logo.bmp` in both `resource` and `boot` partitions.
            for part in ["/dev/block/by-name/resource", "/dev/block/by-name/boot"] {
                let out = std::process::Command::new("/system/xbin/su")
                    .args(["0", "dd", &format!("if={part}"), "bs=65536"])
                    .output();
                match out {
                    Ok(o) if o.status.success() => {
                        if let Some((seek_sec, max_secs)) = find_rsce_logo_sector(&o.stdout) {
                            let count = logo_secs.min(max_secs.max(logo_secs));
                            let dd_cmd = format!(
                                "dd if=\"{logo_path}\" of=\"{part}\" bs=512 seek={seek_sec} count={count} conv=notrunc 2>/dev/null"
                            );
                            match std::process::Command::new("/system/xbin/su")
                                .args(["0", "sh", "-c", &dd_cmd])
                                .status()
                            {
                                Ok(s) if s.success() => alog(&format!(
                                    "Patched {part} logo.bmp at sector {seek_sec} ({count} sectors) -> {slug}"
                                )),
                                Ok(s) => alog(&format!("Patching {part} exited with {s}")),
                                Err(e) => alog(&format!("Patching {part} failed: {e}")),
                            }
                        } else {
                            alog(&format!("No RSCE logo.bmp entry found in {part}; skipping"));
                        }
                    }
                    Ok(o) => alog(&format!("Reading {part} failed: status={}", o.status)),
                    Err(e) => alog(&format!("Reading {part} failed: {e}")),
                }
            }

            // Update boot animation, launcher active_theme.txt, and device_name.txt.
            let cmd = format!(
                "set -e; \
                mount -o rw,remount /system; \
                cp \"{anim_path}\" /system/media/bootanimation.zip; \
                chmod 644 /system/media/bootanimation.zip; \
                chown 0:0 /system/media/bootanimation.zip; \
                echo {slug} > /sdcard/BootThemes/active_theme.txt; \
                echo {device_name} > /sdcard/BootThemes/device_name.txt; \
                sync"
            );
            match std::process::Command::new("/system/xbin/su")
                .args(["0", "sh", "-c", &cmd])
                .status()
            {
                Ok(s) if s.success() => alog(&format!("Applied full family theme: {slug} ({device_name})")),
                Ok(s) => alog(&format!("Boot theme apply exited with {s}")),
                Err(e) => alog(&format!("Boot theme apply failed: {e}")),
            }
        });
}

/// Applies the configured Android screen rotation policy asynchronously via `su`.
///
/// Uses direct `su 0 settings put system ...` calls (without `sh -c`) so rooted
/// RK3326 frames apply auto-rotate or fixed `user_rotation` reliably on startup.
#[cfg(target_os = "android")]
fn set_screen_rotation_async(rot: crate::config::ScreenRotation) {
    use crate::config::ScreenRotation;
    let _ = std::thread::Builder::new()
        .name("rotation-set".to_owned())
        .spawn(move || {
            let run_setting = |key: &str, val: &str| {
                let _ = std::process::Command::new("/system/xbin/su")
                    .args(["0", "settings", "put", "system", key, val])
                    .status();
            };
            match rot {
                ScreenRotation::Auto => {
                    run_setting("accelerometer_rotation", "1");
                }
                ScreenRotation::Deg0 => {
                    run_setting("accelerometer_rotation", "0");
                    run_setting("user_rotation", "0");
                }
                ScreenRotation::Deg90 => {
                    run_setting("accelerometer_rotation", "0");
                    run_setting("user_rotation", "1");
                }
                ScreenRotation::Deg180 => {
                    run_setting("accelerometer_rotation", "0");
                    run_setting("user_rotation", "2");
                }
                ScreenRotation::Deg270 => {
                    run_setting("accelerometer_rotation", "0");
                    run_setting("user_rotation", "3");
                }
            }
            alog(&format!("Applied screen_rotation={rot:?}"));
        });
}

/// Sets the Android screen brightness (`25..=255`) asynchronously via `su`.
#[cfg(target_os = "android")]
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
#[cfg(target_os = "android")]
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
#[cfg(target_os = "android")]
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
    #[cfg(all(target_os = "android", feature = "kitkat"))]
    kitkat_updater::start_background_loop();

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
    set_screen_rotation_async(st.cfg.screen_rotation);

    let mut gfx = gfx::Gfx::new();
    let mut surface: Option<egl::Surface> = None;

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
            PollEvent::Main(
                MainEvent::WindowResized { .. }
                | MainEvent::ConfigChanged { .. }
                | MainEvent::ContentRectChanged { .. },
            ) => {
                if let Some(native_win) = app.native_window() {
                    let nw = native_win.width();
                    let nh = native_win.height();
                    if nw > 0 && nh > 0 {
                        gfx.width = nw;
                        gfx.height = nh;
                    }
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
                    let scale = crate::pointer::effective_ui_scale(
                        gfx.width,
                        gfx.height,
                        st.cfg.ui_scale,
                    );
                    let (x, y) = crate::pointer::scale_pointer(
                        ptr.x(),
                        ptr.y(),
                        gfx.width,
                        gfx.height,
                        st.cfg.ui_scale,
                    );
                    let logical_w = (gfx.width as f32 / scale).round().max(1.0) as i32;
                    let pos = egui::pos2(x, y);

                    if st.overlay_mode == OverlayMode::Hidden && !modal_open {
                        if me.pointer_count() >= 2 {
                            st.hold.cancel();
                            st.pinch_suppress_until_all_up = true;
                            let p0 = me.pointer_at_index(0);
                            let p1 = me.pointer_at_index(1);
                            let dist = ((p1.x() - p0.x()).hypot(p1.y() - p0.y())).max(1.0);
                            match action {
                                MotionAction::PointerDown => {
                                    st.photo_pinch_start_dist = Some(dist);
                                    st.raw_input.events.push(egui::Event::PointerButton {
                                        pos,
                                        button: egui::PointerButton::Primary,
                                        pressed: false,
                                        modifiers: egui::Modifiers::NONE,
                                    });
                                }
                                MotionAction::Move => {
                                    let start = *st.photo_pinch_start_dist.get_or_insert(dist);
                                    if start > 24.0 && dist <= start * 0.85 {
                                        if !st.pinch_fit_active {
                                            st.pinch_fit_active = true;
                                            st.paused = true;
                                            st.hud_toast = Some((
                                                format!(
                                                    "{}  Fit to frame · Tap to resume",
                                                    icons::PAUSE
                                                ),
                                                crate::time::Instant::now(),
                                            ));
                                            alog("Gesture: Pinch-in -> Fit to frame & pause");
                                        }
                                    } else if st.pinch_fit_active
                                        && start > 24.0
                                        && dist >= start * 1.18
                                    {
                                        st.pinch_fit_active = false;
                                        st.paused = false;
                                        st.hud_toast = Some((
                                            format!("{}  Playing", icons::PLAY),
                                            crate::time::Instant::now(),
                                        ));
                                        alog("Gesture: Pinch-out -> Resume slideshow");
                                    }
                                }
                                MotionAction::PointerUp
                                | MotionAction::Up
                                | MotionAction::Cancel => {
                                    st.photo_pinch_start_dist = None;
                                }
                                _ => {}
                            }
                        } else if st.pinch_suppress_until_all_up {
                            if matches!(action, MotionAction::Up | MotionAction::Cancel) {
                                st.pinch_suppress_until_all_up = false;
                                st.photo_pinch_start_dist = None;
                            }
                        } else {
                            let phase = match action {
                                MotionAction::Down => Some(pointer::PointerPhase::Down),
                                MotionAction::Move => Some(pointer::PointerPhase::Move),
                                MotionAction::Up => Some(pointer::PointerPhase::Up),
                                MotionAction::Cancel => Some(pointer::PointerPhase::Cancel),
                                _ => None,
                            };
                            if let Some(phase) = phase {
                                if let Some(g) = st.on_pointer(phase, x, y, modal_open, logical_w) {
                                    pending_gesture = Some(g);
                                }
                            }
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
                            let phase = match action {
                                MotionAction::Down => Some(pointer::PointerPhase::Down),
                                MotionAction::Move => Some(pointer::PointerPhase::Move),
                                MotionAction::Up | MotionAction::Cancel => {
                                    Some(pointer::PointerPhase::Up)
                                }
                                _ => None,
                            };
                            if let Some(phase) = phase {
                                st.on_pointer(phase, x, y, modal_open, gfx.width);
                            }
                        }
                    }
                    InputStatus::Handled
                } else {
                    InputStatus::Unhandled
                }
            }) {}
        }

        let carousel_offset = st.pre_frame(&mut gfx, &config_dir, surface.is_some(), dt, modal_open);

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
    }

    alog("FrameViewer exiting cleanly");
    set_launcher_overlay_visible(true);
    if surface.is_some() {
        if let Some(g) = gfx.gl.as_ref() {
            if let Some(s) = st.outgoing.take() {
                s.destroy(g);
            }
            if let Some(s) = st.prev_slide.take() {
                s.destroy(g);
            }
            if let Some(s) = st.current.take() {
                s.destroy(g);
            }
            if let Some(s) = st.next_slide.take() {
                s.destroy(g);
            }
            if let Some(s) = st.motion_slide.take() {
                s.destroy(g);
            }
            st.motion_player.stop();
        }
    }
    if let Some(s) = surface.take() {
        let _ = egl.make_current(display, None, None, None);
        let _ = egl.destroy_surface(display, s);
    }
    std::process::exit(0);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod rsce_tests {
    use super::find_rsce_logo_sector;

    #[test]
    fn finds_logo_bmp_sector_in_rockchip_rsce() {
        // Synthetic image with RSCE at sector 2, 2 entries: dtb + logo.bmp at rel_sec=217.
        let mut img = vec![0u8; 512 * 6];
        let base = 2 * 512;
        img[base..base + 4].copy_from_slice(b"RSCE");
        img[base + 8] = 1; // header_blks
        img[base + 9] = 1; // tbl_off_blks
        img[base + 10] = 1; // entry_blks
        img[base + 12..base + 16].copy_from_slice(&2u32.to_le_bytes());

        // Entry 0: rk-kernel.dtb
        let e0 = base + 512;
        img[e0..e0 + 4].copy_from_slice(b"ENTR");
        img[e0 + 4..e0 + 17].copy_from_slice(b"rk-kernel.dtb");
        img[e0 + 260..e0 + 264].copy_from_slice(&4u32.to_le_bytes());
        img[e0 + 264..e0 + 268].copy_from_slice(&108855u32.to_le_bytes());

        // Entry 1: logo.bmp
        let e1 = base + 1024;
        img[e1..e1 + 4].copy_from_slice(b"ENTR");
        img[e1 + 4..e1 + 12].copy_from_slice(b"logo.bmp");
        img[e1 + 260..e1 + 264].copy_from_slice(&217u32.to_le_bytes());
        img[e1 + 264..e1 + 268].copy_from_slice(&6220854u32.to_le_bytes());

        assert_eq!(find_rsce_logo_sector(&img), Some((2 + 217, 12151)));
    }
}
