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
use crate::time::Instant;

use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::{spawn_local, future_to_promise};
use web_sys::{HtmlCanvasElement, WebGl2RenderingContext, Window};

use crate::frame_loop::FrameInputs;
use crate::frame_state::FrameState;
use crate::gfx::Gfx;
use crate::pointer::PointerPhase;
use crate::renderer::SlideRenderer;
use crate::ui::UiAction;
use glow::HasContext as _;

struct WebApp {
    st: FrameState,
    gfx: Gfx,
    /// The canvas element: resize updates its backing-store size.
    canvas: HtmlCanvasElement,
    /// Diagnostics: last current slide name logged to the console.
    last_slide_name: Option<String>,
    /// Diagnostics: last queue index logged (advance proof).
    last_idx: Option<usize>,
    /// Diagnostics: accumulated wall time since the last status line.
    diag_accum: f32,
    last_tick: Instant,
    /// Kept alive so the requestAnimationFrame closure is not dropped.
    _raf: Option<Closure<dyn FnMut()>>,
}

thread_local! {
    /// Live app handle so exported wasm functions (`add_photo`) can reach
    /// the running frame state after `start()` returns.
    static APP: RefCell<Option<Rc<RefCell<WebApp>>>> = const { RefCell::new(None) };
}

/// Adds a photo from the browser (file picker or drag-and-drop, called from
/// `index.html`): inserts the bytes into the in-memory web store, shows the
/// photo immediately, and persists it to IndexedDB (returned Promise resolves
/// when the write is durable).
#[wasm_bindgen]
pub fn add_photo(name: &str, bytes: &[u8]) -> js_sys::Promise {
    let name = name.to_owned();
    let owned = bytes.to_vec();
    crate::photos::web_store_insert(&name, owned.clone());
    APP.with(|app| {
        let Some(app) = app.borrow().clone() else {
            return;
        };
        let mut app = app.borrow_mut();
        app.st
            .queue
            .insert_and_select(std::path::PathBuf::from(&name));
        // Force an immediate reload of the current slide. Clone the GL Arc
        // first so the slide fields can be mutably taken without borrowing
        // through the same `app` twice.
        let gl = app.gfx.gl.clone();
        let mut old_slides = Vec::new();
        if let Some(next) = app.st.next_slide.take() {
            old_slides.push(next);
        }
        if let Some(prev) = app.st.prev_slide.take() {
            old_slides.push(prev);
        }
        if let Some(out) = app.st.outgoing.take() {
            old_slides.push(out);
        }
        if let Some(g) = gl.as_ref() {
            for old in old_slides {
                old.destroy(g);
            }
        }
        app.st.pending_curr = None;
        app.st.pending_next = None;
        app.st.pending_prev = None;
        app.st.need_curr_reload = true;
        app.st.hud_toast = Some(("Photo added".to_owned(), Instant::now()));
    });
    future_to_promise(async move {
        crate::web_photos::put(&name, &owned)
            .await
            .map(|()| JsValue::NULL)
    })
}

/// Loads every IndexedDB record into the web store and rescans the queue.
/// Spawned from `start()` so photos survive a page reload.
fn spawn_seed_task(app: &Rc<RefCell<WebApp>>) {
    let app = Rc::clone(app);
    spawn_local(async move {
        match crate::web_photos::load_all().await {
            Ok(records) => {
                let count = records.len();
                web_sys::console::error_1(&format!("pf: seed: {count} records from IndexedDB").into());
                for (name, bytes) in records {
                    crate::photos::web_store_insert(&name, bytes);
                }
                // Rescan the queue against the (now populated) web store.
                let (photo_dir, order, hidden) = {
                    let app = app.borrow();
                    (
                        app.st.cfg.photo_dir.clone(),
                        app.st.cfg.order,
                        app.st.cfg.hidden_photos.clone(),
                    )
                };
                match app.try_borrow_mut() {
                    Ok(mut app) => {
                        app.st
                            .queue
                            .rescan(&photo_dir, order, &hidden);
                        app.st.need_curr_reload = true;
                        web_sys::console::error_1(
                            &format!("pf: seed: queue len {}", app.st.queue.len()).into(),
                        );
                    }
                    Err(_) => web_sys::console::error_1(&"pf: seed: app borrowed".into()),
                }
                crate::alog(&format!("Seeded {count} photos from IndexedDB"));
            }
            Err(e) => web_sys::console::error_1(&format!("pf: seed: load failed: {e:?}").into()),
        }
    });
}

/// TEST HOOK: `?pf_test=import:URL1,URL2` on the page URL. On first load each
/// same-origin URL is fetched, its bytes stored via the IndexedDB `put` path,
/// then the query is stripped (`history.replaceState`) and the page reloads
/// ONCE. After the reload the photos must come from IndexedDB only.
///
/// Second param: `&slide_secs=N` (parsed BEFORE the reload branch) sets the
/// slide duration for this page load only via `PENDING_SLIDE_OVERRIDE`; it is
/// never saved to localStorage.
fn maybe_test_hook(window: Window) {
    let Some(search) = window.location().search().ok() else {
        return;
    };
    let Some(query) = search.strip_prefix('?') else {
        return;
    };
    // slide_secs override applies on every load (also after the import reload).
    if let Some(v) = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("slide_secs="))
        .and_then(|v| v.parse::<f32>().ok())
    {
        let dm = (v * 10.0).round().clamp(10.0, 1200.0) as i32;
        crate::web_photos::PENDING_SLIDE_OVERRIDE.store(dm, std::sync::atomic::Ordering::Relaxed);
        web_sys::console::error_1(&format!("pf: hook: slide_secs override {v}s").into());
    }
    if let Some(u) = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("radio_url="))
    {
        crate::radio::set_pending_radio_url(u.to_owned());
        web_sys::console::error_1(&format!("pf: hook: radio_url override {u}").into());
    }
    let Some(value) = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("pf_test="))
        .map(str::to_owned)
    else {
        return;
    };
    // `pf_test` is a comma-separated list of tokens, e.g.
    // `?pf_test=settings,play_radio,import:a.jpg,b.jpg`.
    let tokens: Vec<&str> = value.split(',').collect();
    if tokens.contains(&"settings") {
        crate::web_photos::PENDING_OPEN_SETTINGS.store(true, std::sync::atomic::Ordering::Relaxed);
        web_sys::console::error_1(&"pf: hook: settings requested".into());
    }
    if tokens.contains(&"play_radio") {
        crate::web_photos::PENDING_PLAY_RADIO.store(true, std::sync::atomic::Ordering::Relaxed);
        web_sys::console::error_1(&"pf: hook: play_radio requested".into());
    }
    if let Some(coors) = tokens.iter().find_map(|t| t.strip_prefix("click:")) {
        if coors == "timer_1m" {
            crate::web_photos::set_pending_click(crate::web_photos::ClickTarget::TimerPlus1m);
            web_sys::console::error_1(&"pf: hook: click timer_1m requested".into());
        } else if let Some((xs, ys)) = coors.split_once(';')
            && let (Ok(x), Ok(y)) = (xs.parse::<f32>(), ys.parse::<f32>())
        {
            crate::web_photos::set_pending_click(crate::web_photos::ClickTarget::Css(x, y));
            web_sys::console::error_1(&format!("pf: hook: click {x},{y} requested").into());
        }
    }
    let Some(spec) = tokens.iter().find_map(|t| t.strip_prefix("import:")) else {
        return;
    };
    let urls: Vec<String> = spec.split(',').map(str::to_owned).collect();
    web_sys::console::error_1(&format!("pf: hook: importing {} urls", urls.len()).into());
    spawn_local(async move {
        for url in &urls {
            let name = url.rsplit('/').next().unwrap_or("photo").to_owned();
            let fetch_promise = window.fetch_with_str(url);
            match wasm_bindgen_futures::JsFuture::from(fetch_promise).await {
                Ok(resp) => {
                    let Ok(buf) =
                        wasm_bindgen_futures::JsFuture::from(resp.dyn_into::<web_sys::Response>().unwrap().array_buffer().unwrap())
                            .await
                    else {
                        continue;
                    };
                    let bytes = js_sys::Uint8Array::new(&buf).to_vec();
                    web_sys::console::error_1(
                        &format!("pf: hook: fetched {url} ({} bytes)", bytes.len()).into(),
                    );
                    crate::photos::web_store_insert(&name, bytes.clone());
                    match crate::web_photos::put(&name, &bytes).await {
                        Ok(()) => web_sys::console::error_1(&format!("pf: hook: put {name} ok").into()),
                        Err(e) => web_sys::console::error_1(&format!("pf: hook: put {name} failed: {e:?}").into()),
                    }
                }
                Err(e) => web_sys::console::error_1(&format!("pf: hook: fetch {url} failed: {e:?}").into()),
            }
        }
        // Strip the query, then reload once: the photos now come from IndexedDB.
        // Keep the test overrides (slide_secs, play_radio, radio_url) across the
        // reload; they are re-applied on every load and never persisted.
        if let Some(w) = web_sys::window() {
            let mut url = w
                .location()
                .pathname()
                .unwrap_or_else(|_| "/".to_owned());
            let mut params: Vec<String> = Vec::new();
            let slide = crate::web_photos::PENDING_SLIDE_OVERRIDE
                .load(std::sync::atomic::Ordering::Relaxed);
            if slide > 0 {
                params.push(format!("slide_secs={}", slide as f32 / 10.0));
            }
            if crate::web_photos::PENDING_PLAY_RADIO.load(std::sync::atomic::Ordering::Relaxed) {
                params.push("play_radio".to_owned());
            }
            if crate::web_photos::PENDING_OPEN_SETTINGS
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                params.push("pf_test=settings".to_owned());
            }
            if let Ok(slot) = crate::radio::PENDING_RADIO_URL.lock()
                && let Some(radio_url) = slot.as_ref() {
                    params.push(format!("radio_url={radio_url}"));
                }
            if !params.is_empty() {
                url = format!("{url}?{}", params.join("&"));
            }
            let _ = w.history().and_then(|h| {
                h.replace_state_with_url(&JsValue::NULL, "", Some(&url))
            });
            let _ = w.location().reload();
        }
    });
}

/// Sizes the canvas backing store to the window (CSS pixels * devicePixelRatio),
/// keeps the CSS size at 100%, and updates the GL size/viewport to match.
fn sync_canvas_size(canvas: &HtmlCanvasElement, gfx: &mut Gfx) {
    let dpr = web_sys::window().map(|w| w.device_pixel_ratio()).unwrap_or(1.0);
    let css_w = web_sys::window()
        .and_then(|w| w.inner_width().ok())
        .and_then(|v| v.as_f64())
        .unwrap_or(1280.0);
    let css_h = web_sys::window()
        .and_then(|w| w.inner_height().ok())
        .and_then(|v| v.as_f64())
        .unwrap_or(800.0);
    let w = (css_w * dpr).round() as i32;
    let h = (css_h * dpr).round() as i32;
    canvas.set_width(w.max(1) as u32);
    canvas.set_height(h.max(1) as u32);
    if let Ok(style) = canvas.style().set_property("width", "100%") {
        let _ = style;
    }
    let _ = canvas.style().set_property("height", "100%");
    gfx.width = w;
    gfx.height = h;
    if let Some(gl_ctx) = gfx.gl.as_ref() {
        // SAFETY: the glow context is only ever used from this thread.
        unsafe {
            gl_ctx.viewport(0, 0, gfx.width, gfx.height);
        }
    }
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
        if let Some(window) = web_sys::window()
            && let Some(document) = window.document()
                && let Some(el) = document.get_element_by_id("err") {
                    el.set_text_content(Some(&msg));
                }
        eprintln!("{msg}");
    }));

    let window: Window = web_sys::window().ok_or("no window")?;
    let document = window.document().ok_or("no document")?;
    let canvas = document
        .get_element_by_id(canvas_id)
        .ok_or("canvas element not found")?
        .dyn_into::<HtmlCanvasElement>()?;

    // Size the canvas to the window; gfx is sized right after creation.
    let gl = canvas
        .get_context("webgl2")?
        .ok_or("no webgl2 context")?
        .dyn_into::<WebGl2RenderingContext>()?;
    // WebGL2 is single-threaded in the browser; the non-Send glow context is
    // only ever used from this thread.
    #[allow(clippy::arc_with_non_send_sync)]
    let glow_ctx = std::sync::Arc::new(glow::Context::from_webgl2_context(
        gl.clone().unchecked_into(),
    ));



    let mut gfx = Gfx::new();
    sync_canvas_size(&canvas, &mut gfx);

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
    // TEST HOOK (runs after FrameState::new): `?pf_test=...&slide_secs=N`
    // overrides the slide timers for this page load only.
    maybe_test_hook(window.clone());
    let override_dm = crate::web_photos::PENDING_SLIDE_OVERRIDE
        .load(std::sync::atomic::Ordering::Relaxed);
    if override_dm > 0 {
        st.cfg.slide_secs = (override_dm as f32) / 10.0;
        st.draft_cfg.slide_secs = st.cfg.slide_secs;
        st.cfg.transition_secs = 1.0;
        st.draft_cfg.transition_secs = 1.0;
    }

    let mut app = WebApp {
        st,
        gfx,
        canvas: canvas.clone(),
        last_slide_name: None,
        last_idx: None,
        diag_accum: 0.0,
        last_tick: Instant::now(),
        _raf: None,
    };

    // Mouse events -> on_pointer / on_scroll.
    attach_mouse_listeners(&window, &canvas, &mut app.st);

    // Drive the frame loop with requestAnimationFrame.
    let app_ref = Rc::new(RefCell::new(app));

    // Window resize -> canvas backing store + gfx size + GL viewport.
    {
        let app_r = Rc::clone(&app_ref);
        let closure = Closure::wrap(Box::new(move || {
            let mut app = app_r.borrow_mut();
            let canvas = app.canvas.clone();
            sync_canvas_size(&canvas, &mut app.gfx);
        }) as Box<dyn FnMut()>);
        let _ = window.add_event_listener_with_callback("resize", closure.as_ref().unchecked_ref());
        closure.forget();
    }

    APP.with(|a| *a.borrow_mut() = Some(Rc::clone(&app_ref)));
    spawn_seed_task(&app_ref);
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

    // Keep the canvas/gfx size in sync with the window BEFORE any test hook
    // runs (the hooks use canvas.width()/height()).
    {
        let canvas = app.canvas.clone();
        sync_canvas_size(&canvas, &mut app.gfx);
    }

    // TEST HOOK: `&play_radio` starts the radio once on the first tick
    // (browser autoplay must be allowed; see xshot.sh user prefs).
    if crate::web_photos::PENDING_PLAY_RADIO.swap(false, std::sync::atomic::Ordering::Relaxed) {
        app.st.radio.play();
        web_sys::console::error_1(&"pf: radio play requested by hook".into());
    }
    // TEST HOOK: `&click=X;Y` (CSS px) or `&click:timer_1m` synthesizes one
    // Down+Up through the same scaling pipeline as the real mouse handlers,
    // proving hit-testing is aligned at scaled sizes. Consumed once.
    if let Some(target) = crate::web_photos::take_pending_click() {
        let (cw, ch) = (app.canvas.width() as f32, app.canvas.height() as f32);
        let (design_x, design_y) = match target {
            crate::web_photos::ClickTarget::TimerPlus1m => {
                // Wait until at least one widget frame has been drawn with a
                // captured "+1m" rect whose screen width matches the current
                // design width; the very first egui pass runs before
                // screen_rect is set and must be ignored.
                let frames =
                    crate::widgets::TIMER_PLUS1M_FRAMES.load(std::sync::atomic::Ordering::Relaxed);
                let ppp = crate::pointer::web_ui_scale(cw as i32, ch as i32);
                let design_w = cw / ppp;
                let valid = crate::widgets::TIMER_PLUS1M_RECT
                    .lock()
                    .ok()
                    .and_then(|slot| *slot)
                    .filter(|(_, screen_w)| (*screen_w - design_w).abs() < 1.0);
                match valid {
                    Some((rect, _)) if frames > 0 => {
                        web_sys::console::error_1(
                            &format!(
                                "pf: hook: timer_1m frames={frames} rect={rect:?} design_w={design_w:.0}"
                            )
                            .into(),
                        );
                        let center = rect.center();
                        (center.x, center.y)
                    }
                    _ => {
                        crate::web_photos::set_pending_click(target);
                        (0.0, 0.0)
                    }
                }
            }
            crate::web_photos::ClickTarget::Css(cx, cy) => {
                let dpr = web_sys::window().map(|w| w.device_pixel_ratio()).unwrap_or(1.0);
                let css_w = web_sys::window()
                    .and_then(|w| w.inner_width().ok())
                    .and_then(|v| v.as_f64())
                    .unwrap_or(cw as f64 / dpr) as f32;
                let css_h = web_sys::window()
                    .and_then(|w| w.inner_height().ok())
                    .and_then(|v| v.as_f64())
                    .unwrap_or(ch as f64 / dpr) as f32;
                // CSS px -> canvas px -> design points (same as real handlers).
                let x = cx / css_w * cw;
                let y = cy / css_h * ch;
                crate::pointer::web_scale_pointer(x, y, cw as i32, ch as i32)
            }
        };
        if design_x != 0.0 || design_y != 0.0 {
            web_sys::console::error_1(
                &format!("pf: hook: click design={design_x:.0},{design_y:.0}").into(),
            );
            app.st.on_pointer(
                PointerPhase::Down,
                design_x,
                design_y,
                false,
                cw as i32,
            );
            app.st.on_pointer(PointerPhase::Up, design_x, design_y, false, cw as i32);
            let rem = app.st.widget_state.timer_remaining();
            web_sys::console::error_1(&format!("pf: hook: timer remaining after click={rem}s").into());
        }
    }
    if crate::web_photos::PENDING_OPEN_SETTINGS.swap(false, std::sync::atomic::Ordering::Relaxed) {
        app.st.draft_cfg = app.st.cfg.clone();
        app.st.overlay_mode = crate::ui::OverlayMode::Config;
        app.st.ui_state.tab = crate::ui::SettingsTab::Device;
        web_sys::console::error_1(&"pf: settings opened by hook".into());
    }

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

    let idx = app.st.queue.current_idx();
    if app.last_idx != Some(idx) {
        let name = app
            .st
            .current
            .as_ref()
            .map(|s| s.name.clone())
            .unwrap_or_else(|| "none".to_owned());
        web_sys::console::error_1(
            &format!(
                "pf: slide index={idx} name={name} slide_secs={}",
                app.st.cfg.slide_secs,
            )
            .into(),
        );
        app.last_idx = Some(idx);
        app.last_slide_name = Some(name);
        app.diag_accum = 0.0;
    }
    app.diag_accum += dt;
    if app.diag_accum >= 5.0 {
        app.diag_accum = 0.0;
        let cur = app
            .st
            .current
            .as_ref()
            .map(|s| format!("{} elapsed={:.1}", s.name, s.elapsed))
            .unwrap_or_else(|| "none".to_owned());
        let next = app
            .st
            .next_slide
            .as_ref()
            .map(|s| s.name.clone())
            .unwrap_or_else(|| "none".to_owned());
        web_sys::console::error_1(
            &format!(
                "pf: tick idx={} cur={cur} next={next} decoding={} paused={} overlay={:?}",
                app.st.queue.current_idx(),
                app.st.queue.is_decoding(),
                app.st.paused,
                app.st.overlay_mode,
            )
            .into(),
        );
    }

    // Schedule the next frame.
    if let Some(window) = web_sys::window()
        && let Some(raf) = &app._raf {
            let _ = window.request_animation_frame(raf.as_ref().unchecked_ref());
        }
}

fn attach_mouse_listeners(_window: &Window, canvas: &HtmlCanvasElement, st: &mut FrameState) {
    let st_ref = Rc::new(RefCell::new(st));

    // Mouse down / up -> PointerPhase::Down / Up.
    for (event_name, phase) in [
        ("mousedown", PointerPhase::Down),
        ("mouseup", PointerPhase::Up),
    ] {
        let st_c = Rc::clone(&st_ref);
        let closure = Closure::wrap(Box::new(move |e: web_sys::MouseEvent| {
            let rect = match e.target()
                .and_then(|t| t.dyn_into::<web_sys::Element>().ok()).map(|el| el.get_bounding_client_rect())
            {
                Some(r) => r,
                None => return,
            };
            // Web-only: CSS px -> canvas px -> egui design points, so hit-
            // testing lines up with the scaled UI (see pointer.rs).
            let css_w = rect.width().max(1.0) as f32;
            let css_h = rect.height().max(1.0) as f32;
            let x = (e.client_x() as f64 - rect.left()) as f32 / css_w * canvas.width() as f32;
            let y = (e.client_y() as f64 - rect.top()) as f32 / css_h * canvas.height() as f32;
            let (x, y) = crate::pointer::web_scale_pointer(x, y, canvas.width() as i32, canvas.height() as i32);
            let pending_pair = st_c.borrow().web_server.pending_pair();
            let pending_quickshare = st_c.borrow().quickshare.pending();
            let modal_open = st_c
                .borrow()
                .widget_state
                .is_modal_open(pending_pair.is_some(), pending_quickshare.is_some());
            st_c.borrow_mut().on_pointer(phase, x, y, modal_open, canvas.width() as i32);
        }) as Box<dyn FnMut(web_sys::MouseEvent)>);
        let _ = canvas.add_event_listener_with_callback(event_name, closure.as_ref().unchecked_ref());
        closure.forget();
    }

    // Mouse move -> PointerPhase::Move.
    {
        let st_c = Rc::clone(&st_ref);
        let closure = Closure::wrap(Box::new(move |e: web_sys::MouseEvent| {
            let rect = match e.target()
                .and_then(|t| t.dyn_into::<web_sys::Element>().ok()).map(|el| el.get_bounding_client_rect())
            {
                Some(r) => r,
                None => return,
            };
            // Web-only: CSS px -> canvas px -> egui design points (see pointer.rs).
            let css_w = rect.width().max(1.0) as f32;
            let css_h = rect.height().max(1.0) as f32;
            let x = (e.client_x() as f64 - rect.left()) as f32 / css_w * canvas.width() as f32;
            let y = (e.client_y() as f64 - rect.top()) as f32 / css_h * canvas.height() as f32;
            let (x, y) = crate::pointer::web_scale_pointer(x, y, canvas.width() as i32, canvas.height() as i32);
            let pending_pair = st_c.borrow().web_server.pending_pair();
            let pending_quickshare = st_c.borrow().quickshare.pending();
            let modal_open = st_c
                .borrow()
                .widget_state
                .is_modal_open(pending_pair.is_some(), pending_quickshare.is_some());
            st_c.borrow_mut().on_pointer(PointerPhase::Move, x, y, modal_open, canvas.width() as i32);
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
}