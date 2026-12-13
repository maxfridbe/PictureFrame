//! Linux desktop entry point (feature `linux`).
//!
//! Runs the REAL PictureFrame UI: winit window + glutin GL context feeding
//! the same shared frame loop (`FrameState::pre_frame` / `draw_frame` /
//! `after_frame`) that `android_main` drives. Mouse left-button/cursor events
//! become `PointerPhase` events in physical pixels; Escape or window close
//! quits; resize updates `gfx.width`/`gfx.height`.

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use glutin::config::ConfigTemplateBuilder;
use glutin::context::{ContextApi, ContextAttributesBuilder, NotCurrentGlContext, PossiblyCurrentContext, Version};
use glutin::display::{GetGlDisplay, GlDisplay};
use glutin::surface::{GlSurface, Surface, SurfaceAttributesBuilder, WindowSurface};
use glutin_winit::DisplayBuilder;
use raw_window_handle::HasWindowHandle;
use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowAttributes, WindowId};

use crate::config::FrameConfig;
use crate::frame_loop::FrameInputs;
use crate::frame_state::FrameState;
use crate::gfx::Gfx;
use crate::pointer::PointerPhase;
use crate::renderer::SlideRenderer;
use crate::ui::{GestureEvent, UiAction};

/// Target frame interval (~16 ms), matching android_main's pacing.
const FRAME_INTERVAL: Duration = Duration::from_millis(16);

/// Resolves the Linux config directory (`$XDG_CONFIG_HOME/frame_viewer` or
/// `$HOME/.config/frame_viewer`), creating it.
fn linux_config_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("frame_viewer");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Sets `cfg.photo_dir` from `$PF_PHOTO_DIR` or `$HOME/Pictures` when no
/// config file exists yet or the env var is set, then saves.
fn patch_photo_dir(config_dir: &PathBuf) {
    let want = std::env::var("PF_PHOTO_DIR")
        .ok()
        .or_else(|| std::env::var("HOME").ok().map(|h| format!("{h}/Pictures")));
    let Some(want) = want else { return };
    let cfg_path = FrameConfig::file_path(config_dir);
    if cfg_path.exists() && std::env::var("PF_PHOTO_DIR").is_err() {
        return; // existing config wins unless PF_PHOTO_DIR is explicitly set
    }
    let mut cfg = FrameConfig::load(config_dir);
    if cfg.photo_dir != want {
        cfg.photo_dir = want;
        cfg.save(config_dir);
    }
}

struct App {
    st: FrameState,
    gfx: Gfx,
    config_dir: PathBuf,
    window: Option<Window>,
    surface: Option<Surface<WindowSurface>>,
    gl_context: Option<PossiblyCurrentContext>,
    last_tick: Instant,
    cursor: Option<(f64, f64)>,
    mouse_down: bool,
    pending_gesture: Option<GestureEvent>,
    frame_count: u64,
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }

        let window_attributes = WindowAttributes::default()
            .with_title("PictureFrame")
            .with_inner_size(winit::dpi::PhysicalSize::new(1280, 720));

        let display_builder =
            DisplayBuilder::new().with_window_attributes(Some(window_attributes));

        let template = ConfigTemplateBuilder::new()
            .with_alpha_size(8)
            .with_transparency(false);

        let (window, gl_config) = display_builder
            .build(event_loop, template, |mut configs| {
                configs.next().expect("no suitable GL config found")
            })
            .expect("no suitable GL config found");

        let window = window.expect("window creation failed");

        let gl_display = gl_config.display();
        let raw_handle = window.window_handle().expect("no window handle").as_raw();

        // Prefer a GLES 2 context (matches the Android ES 2.0 path); fall
        // back to desktop GL if the driver has no GLES.
        let gles_attrs = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::Gles(Some(Version::new(2, 0))))
            .build(Some(raw_handle));
        let not_current = unsafe { gl_display.create_context(&gl_config, &gles_attrs) }
            .or_else(|_| {
                let desktop_attrs = ContextAttributesBuilder::new()
                    .with_context_api(ContextApi::OpenGl(None))
                    .build(Some(raw_handle));
                unsafe { gl_display.create_context(&gl_config, &desktop_attrs) }
            })
            .expect("failed to create GL context");

        let surface_attributes = SurfaceAttributesBuilder::<WindowSurface>::new().build(
            raw_handle,
            NonZeroU32::new(1280).unwrap(),
            NonZeroU32::new(720).unwrap(),
        );
        let surface: Surface<WindowSurface> = unsafe {
            gl_display
                .create_window_surface(&gl_config, &surface_attributes)
                .expect("failed to create window surface")
        };
        // Make the context current AFTER the window surface exists, matching
        // the Android path (surface first, then make_current) so the first
        // paint actually reaches the visible surface.
        let gl_context = not_current
            .make_current(&surface)
            .expect("make_current failed");

        let glow_ctx = std::sync::Arc::new(unsafe {
            glow::Context::from_loader_function_cstr(|name| {
                gl_display.get_proc_address(name) as *const _
            })
        });

        match SlideRenderer::new(std::sync::Arc::clone(&glow_ctx)) {
            Ok(r) => self.gfx.slide_renderer = Some(r),
            Err(e) => crate::alog(&format!("SlideRenderer error: {e:#}")),
        }
        match egui_glow::Painter::new(
            std::sync::Arc::clone(&glow_ctx),
            "",
            Some(egui_glow::ShaderVersion::Es300),
            false,
        ) {
            Ok(p) => self.gfx.egui_painter = Some(p),
            Err(e) => crate::alog(&format!("egui_glow error: {e:?}")),
        }
        match egui_glow::Painter::new(
            std::sync::Arc::clone(&glow_ctx),
            "",
            Some(egui_glow::ShaderVersion::Es300),
            false,
        ) {
            Ok(p) => self.gfx.clock_painter = Some(p),
            Err(e) => crate::alog(&format!("egui_glow(clock) error: {e:?}")),
        }
        self.gfx.gl = Some(glow_ctx);

        let size = window.inner_size();
        self.gfx.width = size.width as i32;
        self.gfx.height = size.height as i32;

        self.window = Some(window);
        self.surface = Some(surface);
        self.gl_context = Some(gl_context);
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::KeyboardInput {
                event: key_event,
                ..
            } => {
                if key_event.state == ElementState::Pressed
                    && key_event.logical_key == Key::Named(NamedKey::Escape)
                {
                    event_loop.exit();
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if button == MouseButton::Left
                    && let Some((x, y)) = self.cursor
                {
                    let phase = match state {
                        ElementState::Pressed => {
                            self.mouse_down = true;
                            PointerPhase::Down
                        }
                        ElementState::Released => {
                            self.mouse_down = false;
                            PointerPhase::Up
                        }
                    };
                    let pending_pair = self.st.web_server.pending_pair();
                    let pending_quickshare = self.st.quickshare.pending();
                    let modal_open = self.st.widget_state.is_modal_open(
                        pending_pair.is_some(),
                        pending_quickshare.is_some(),
                    );
                    let scale = crate::pointer::effective_ui_scale(
                        self.gfx.width,
                        self.gfx.height,
                        self.st.cfg.ui_scale,
                    );
                    let (lx, ly) = crate::pointer::scale_pointer(
                        x as f32,
                        y as f32,
                        self.gfx.width,
                        self.gfx.height,
                        self.st.cfg.ui_scale,
                    );
                    let logical_w = (self.gfx.width as f32 / scale).round().max(1.0) as i32;
                    if let Some(gev) = self.st.on_pointer(phase, lx, ly, modal_open, logical_w) {
                        self.pending_gesture = Some(gev);
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = Some((position.x, position.y));
                let scale = crate::pointer::effective_ui_scale(
                    self.gfx.width,
                    self.gfx.height,
                    self.st.cfg.ui_scale,
                );
                let (lx, ly) = crate::pointer::scale_pointer(
                    position.x as f32,
                    position.y as f32,
                    self.gfx.width,
                    self.gfx.height,
                    self.st.cfg.ui_scale,
                );
                let logical_w = (self.gfx.width as f32 / scale).round().max(1.0) as i32;
                if self.mouse_down {
                    let pending_pair = self.st.web_server.pending_pair();
                    let pending_quickshare = self.st.quickshare.pending();
                    let modal_open = self.st.widget_state.is_modal_open(
                        pending_pair.is_some(),
                        pending_quickshare.is_some(),
                    );
                    if let Some(gev) =
                        self.st
                            .on_pointer(PointerPhase::Move, lx, ly, modal_open, logical_w)
                    {
                        self.pending_gesture = Some(gev);
                    }
                } else {
                    self.st
                        .raw_input
                        .events
                        .push(egui::Event::PointerMoved(egui::pos2(lx, ly)));
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y * 50.0,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32,
                };
                self.st.on_scroll(dy);
            }
            WindowEvent::Resized(size) => {
                self.gfx.width = size.width as i32;
                self.gfx.height = size.height as i32;
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        self.frame_count += 1;
        let Some(window) = self.window.as_ref() else {
            return;
        };
        let Some(gl_context) = self.gl_context.as_ref() else {
            return;
        };
        let Some(surface) = self.surface.as_ref() else {
            return;
        };

        let now = Instant::now();
        let dt = (now - self.last_tick).as_secs_f32().min(0.1);
        self.last_tick = now;

        let pending_pair = self.st.web_server.pending_pair();
        let pending_quickshare = self.st.quickshare.pending();
        let quickshare_converting = self.st.quickshare.converting();
        let modal_open = self
            .st
            .widget_state
            .is_modal_open(pending_pair.is_some(), pending_quickshare.is_some());

        // Clear BEFORE the shared draw so the slide/egui passes are not
        // erased afterwards.
        let glow_ctx: &glow::Context = self.gfx.gl.as_ref().expect("glow context missing");
        unsafe {
            glow::HasContext::clear_color(glow_ctx, 0.0, 0.0, 0.0, 1.0);
            glow::HasContext::clear(glow_ctx, glow::COLOR_BUFFER_BIT);
        }

        let carousel_offset = self
            .st
            .pre_frame(&mut self.gfx, &self.config_dir, true, dt, modal_open);

        let net_snap = self.st.net_services.snapshot();
        let inputs = FrameInputs {
            pending_gesture: self.pending_gesture.take(),
            modal_open,
            pending_pair,
            pending_quickshare,
            quickshare_converting,
            dt,
        };
        let ui_action = self
            .st
            .draw_frame(&mut self.gfx, &self.config_dir, &net_snap, &inputs, carousel_offset);

        let _ = surface.swap_buffers(gl_context);

        // Sync timer alarm ringer state (AAudio is Android-only; this is a
        // no-op off Android but keeps the shared loop identical).
        if self.st.widget_state.is_timer_alarming() {
            self.st.alarm_ringer.start();
        } else {
            self.st.alarm_ringer.stop();
        }

        if !self
            .st
            .after_frame(&mut self.gfx, &self.config_dir, ui_action.unwrap_or(UiAction::None))
        {
            _event_loop.exit();
        }

        window.request_redraw();

        let elapsed = now.elapsed();
        if elapsed < FRAME_INTERVAL {
            std::thread::sleep(FRAME_INTERVAL - elapsed);
        }
    }
}

/// Runs the real PictureFrame UI on Linux. Called by the `picture-frame` bin.
pub fn run_linux() {
    let config_dir = linux_config_dir();
    patch_photo_dir(&config_dir);

    let event_loop = winit::event_loop::EventLoop::builder()
        .build()
        .expect("event loop build failed");
    event_loop.set_control_flow(ControlFlow::Poll);

    let mut st = FrameState::new(&config_dir);
    st.last_tick = Instant::now();
    // TEST HOOK: PF_OPEN_SETTINGS=1 opens the Settings screen on the first
    // frame (for screenshots / automated checks), on the Device tab where the
    // version text lives.
    if std::env::var("PF_OPEN_SETTINGS").ok().as_deref() == Some("1") {
        st.draft_cfg = st.cfg.clone();
        st.overlay_mode = crate::ui::OverlayMode::Config;
        st.ui_state.tab = crate::ui::SettingsTab::Device;
    }
    // TEST HOOK: PF_OPEN_CALENDAR=day|week|month|year opens the fullscreen
    // calendar directly in that view on the first frame (automated checks).
    if let Ok(v) = std::env::var("PF_OPEN_CALENDAR") {
        let view = match v.as_str() {
            "day" => crate::calendar_dates::CalView::Day,
            "month" => crate::calendar_dates::CalView::Month,
            "year" => crate::calendar_dates::CalView::Year,
            _ => crate::calendar_dates::CalView::Week,
        };
        st.widget_state.open_calendar_view(view);
    }

    event_loop
        .run_app(&mut App {
            st,
            gfx: Gfx::new(),
            config_dir,
            window: None,
            surface: None,
            gl_context: None,
            last_tick: Instant::now(),
            cursor: None,
            mouse_down: false,
            pending_gesture: None,
            frame_count: 0,
        })
        .expect("event loop error");
}