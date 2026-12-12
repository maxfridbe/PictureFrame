//! Web (wasm32) entry point.
//!
//! Runs the REAL PictureFrame UI on a WebGL2 canvas via the same shared
//! frame loop (`FrameState::pre_frame` / `draw_frame` / `after_frame`) that
//! `android_main` and `linux_main` drive. Mouse events become `PointerPhase`
//! events; the frame loop is driven by `requestAnimationFrame`. Photos,
//! localStorage persistence and real networking arrive in later steps; this
//! step only needs the UI (clock, widget cards) to render.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;
use crate::time::Instant;

use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{HtmlCanvasElement, WebGl2RenderingContext, Window};

use crate::frame_loop::FrameInputs;
use crate::frame_state::FrameState;
use crate::gfx::Gfx;
use crate::pointer::PointerPhase;
use crate::renderer::SlideRenderer;
use crate::ui::UiAction;

/// Target frame interval (~16 ms), matching the other entry points.
const FRAME_INTERVAL: Duration = Duration::from_millis(16);

struct WebApp {
    st: FrameState,
    gfx: Gfx,
    last_tick: Instant,
    /// Kept alive so the requestAnimationFrame closure is not dropped.
    _raf: Option<Closure<dyn FnMut()>>,
}

/// Starts the PictureFrame UI on the canvas with the given element id.
///
/// Called from `index.html` as `start("frame")` after `init()`.
#[wasm_bindgen]
pub fn start(canvas_id: &str) -> Result<(), JsValue> {
    // Surface wasm panics in the page's visible error <pre> so they can be
    // screenshotted (console_error_panic_hook alone is invisible in tests).
    std::panic::set_hook(Box::new(|info| {
        let msg = format!("PANIC: {info}");
        if let Some(window) = web_sys::window() {
            if let Some(document) = window.document() {
                if let Some(el) = document.get_element_by_id("err") {
                    let _ = el.set_text_content(Some(&msg));
                }
            }
        }
        eprintln!("{msg}");
    }));

    let window: Window = web_sys::window().ok_or("no window")?;
    let document = window.document().ok_or("no document")?;
    let canvas = document
        .get_element_by_id(canvas_id)
        .ok_or("canvas element not found")?
        .dyn_into::<HtmlCanvasElement>()?;

    // Size the canvas to the window (CSS pixels * devicePixelRatio).
    let dpr = window.device_pixel_ratio();
    let css_w = window.inner_width()?.as_f64().unwrap_or(1280.0);
    let css_h = window.inner_height()?.as_f64().unwrap_or(720.0);
    canvas.set_width((css_w * dpr) as u32);
    canvas.set_height((css_h * dpr) as u32);
    canvas.style().set_property("width", "100%")?;
    canvas.style().set_property("height", "100%")?;

    let gl = canvas
        .get_context("webgl2")?
        .ok_or("no webgl2 context")?
        .dyn_into::<WebGl2RenderingContext>()?;
    let glow_ctx = std::sync::Arc::new(unsafe {
        glow::Context::from_webgl2_context(gl.clone().unchecked_into())
    });

    let mut gfx = Gfx::new();
    gfx.width = canvas.width() as i32;
    gfx.height = canvas.height() as i32;

    match SlideRenderer::new(std::sync::Arc::clone(&glow_ctx)) {
        Ok(r) => gfx.slide_renderer = Some(r),
        Err(e) => crate::alog(&format!("SlideRenderer error: {e:#}")),
    }
    // WebGL2 is a GLES3 context: use the same shader version choice as the
    // Linux path (step 3e) so sRGB font textures render correctly.
    for painter in [&mut gfx.egui_painter, &mut gfx.clock_painter] {
        match egui_glow::Painter::new(
            std::sync::Arc::clone(&glow_ctx),
            "",
            Some(egui_glow::ShaderVersion::Es300),
            false,
        ) {
            Ok(p) => *painter = Some(p),
            Err(e) => crate::alog(&format!("egui_glow error: {e:?}")),
        }
    }
    gfx.gl = Some(glow_ctx);

    // Dummy config dir: std::fs fails silently on wasm, FrameConfig::load
    // falls back to defaults (localStorage persistence is step 4c).
    let config_dir = std::path::PathBuf::from(".");
    let mut st = FrameState::new(&config_dir);

    let mut app = WebApp {
        st,
        gfx,
        last_tick: Instant::now(),
        _raf: None,
    };

    // Mouse events -> on_pointer / on_scroll.
    attach_mouse_listeners(&window, &canvas, &mut app.st);

    // Drive the frame loop with requestAnimationFrame.
    let app_ref = Rc::new(RefCell::new(app));
    let app_for_raf = Rc::clone(&app_ref);
    let closure = Closure::wrap(Box::new(move || {
        tick(&app_for_raf);
    }) as Box<dyn FnMut()>);
    app_ref.borrow_mut()._raf = Some(closure);
    // Schedule the first frame while the closure borrow is still alive.
    {
        let app = app_ref.borrow();
        if let Some(raf) = app._raf.as_ref() {
            let _ = web_sys::window()
                .map(|w| w.request_animation_frame(raf.as_ref().unchecked_ref()));
        }
    }

    Ok(())
}

fn tick(app: &Rc<RefCell<WebApp>>) {
    let mut app = app.borrow_mut();
    let config_dir = std::path::PathBuf::from(".");
    let now = Instant::now();
    let dt = (now - app.last_tick).as_secs_f32().min(0.1);
    app.last_tick = now;

    let pending_pair = app.st.web_server.pending_pair();
    let pending_quickshare = app.st.quickshare.pending();
    let quickshare_converting = app.st.quickshare.converting();
    let modal_open = app
        .st
        .widget_state
        .is_modal_open(pending_pair.is_some(), pending_quickshare.is_some());

    // No EGL surface on web: surface_ready is always true once GL exists.
    let carousel_offset = {
        let WebApp { st, gfx, .. } = &mut *app;
        st.pre_frame(gfx, &config_dir, true, dt, modal_open)
    };

    let net_snap = app.st.net_services.snapshot();
    let inputs = FrameInputs {
        pending_gesture: None,
        modal_open,
        pending_pair,
        pending_quickshare,
        quickshare_converting,
        dt,
    };
    let ui_action = {
        let WebApp { st, gfx, .. } = &mut *app;
        st.draw_frame(gfx, &config_dir, &net_snap, &inputs, carousel_offset)
    };

    // WebGL: no swap needed (the browser presents automatically).
    if app.st.widget_state.is_timer_alarming() {
        app.st.alarm_ringer.start();
    } else {
        app.st.alarm_ringer.stop();
    }
    let should_continue = {
        let WebApp { st, gfx, .. } = &mut *app;
        st.after_frame(gfx, &config_dir, ui_action.unwrap_or(UiAction::None))
    };
    if !should_continue {
        // Quit: stop scheduling frames.
        return;
    }

    // No sleep on web: requestAnimationFrame paces the loop (~16 ms).

    // Schedule the next frame.
    if let Some(window) = web_sys::window() {
        if let Some(raf) = &app._raf {
            let _ = window.request_animation_frame(raf.as_ref().unchecked_ref());
        }
    }
}

fn attach_mouse_listeners(window: &Window, canvas: &HtmlCanvasElement, st: &mut FrameState) {
    let st_ref = Rc::new(RefCell::new(st));

    // Mouse down / up -> PointerPhase::Down / Up.
    for (event_name, phase) in [
        ("mousedown", PointerPhase::Down),
        ("mouseup", PointerPhase::Up),
    ] {
        let st_c = Rc::clone(&st_ref);
        let width = canvas.width() as i32;
        let closure = Closure::wrap(Box::new(move |e: web_sys::MouseEvent| {
            let rect = match e.target()
                .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                .and_then(|el| Some(el.get_bounding_client_rect()))
            {
                Some(r) => r,
                None => return,
            };
            let x = (e.client_x() as f64 - rect.left()) as f32;
            let y = (e.client_y() as f64 - rect.top()) as f32;
            let pending_pair = st_c.borrow().web_server.pending_pair();
            let pending_quickshare = st_c.borrow().quickshare.pending();
            let modal_open = st_c
                .borrow()
                .widget_state
                .is_modal_open(pending_pair.is_some(), pending_quickshare.is_some());
            st_c.borrow_mut().on_pointer(phase, x, y, modal_open, width);
        }) as Box<dyn FnMut(web_sys::MouseEvent)>);
        let _ = canvas.add_event_listener_with_callback(event_name, closure.as_ref().unchecked_ref());
        closure.forget();
    }

    // Mouse move -> PointerPhase::Move.
    {
        let st_c = Rc::clone(&st_ref);
        let width = canvas.width() as i32;
        let closure = Closure::wrap(Box::new(move |e: web_sys::MouseEvent| {
            let rect = match e.target()
                .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                .and_then(|el| Some(el.get_bounding_client_rect()))
            {
                Some(r) => r,
                None => return,
            };
            let x = (e.client_x() as f64 - rect.left()) as f32;
            let y = (e.client_y() as f64 - rect.top()) as f32;
            let pending_pair = st_c.borrow().web_server.pending_pair();
            let pending_quickshare = st_c.borrow().quickshare.pending();
            let modal_open = st_c
                .borrow()
                .widget_state
                .is_modal_open(pending_pair.is_some(), pending_quickshare.is_some());
            st_c.borrow_mut().on_pointer(PointerPhase::Move, x, y, modal_open, width);
        }) as Box<dyn FnMut(web_sys::MouseEvent)>);
        let _ = canvas.add_event_listener_with_callback("mousemove", closure.as_ref().unchecked_ref());
        closure.forget();
    }

    // Wheel -> on_scroll.
    {
        let st_c = Rc::clone(&st_ref);
        let closure = Closure::wrap(Box::new(move |e: web_sys::WheelEvent| {
            st_c.borrow_mut().on_scroll(e.delta_y() as f32);
        }) as Box<dyn FnMut(web_sys::WheelEvent)>);
        let _ = canvas.add_event_listener_with_callback("wheel", closure.as_ref().unchecked_ref());
        closure.forget();
    }

    // Window resize -> update gfx size (stored on the canvas element style).
    let _ = window;
}