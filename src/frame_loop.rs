//! Shared per-frame update + draw logic, split from `android_main` so the
//! same code drives the native Linux and web entry points.
//!
//! Region C (update + draw) and region D (post-swap action translation) from
//! the old Android main loop live here. Nothing in this module mentions
//! `egl`, `AndroidApp`, `MainEvent` or `InputEvent`; those stay Android-side.

use std::path::PathBuf;
use std::time::Duration;
use crate::time::Instant;

use crate::config::DisplayMode;
use crate::gfx::Gfx;
use crate::icons;
use crate::net_services::NetSnapshot;
use crate::quickshare::{ConversionStatus, PendingQuickShare};
use crate::renderer::{CARD_GAP_PX, CLOCK_FBO_H, CLOCK_FBO_W};

/// One-shot diagnostic flag (web builds only).
#[cfg(target_arch = "wasm32")]
static DIAG_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
use crate::ui::{GestureEvent, StatusSnapshot, UiAction, draw_overlay};
use crate::webserver::PendingPair;
use crate::widgets::{LEFT_MARGIN, WidgetAction, draw_inverted_clock, draw_styled_clock};

use crate::frame_state::FrameState;

/// Inputs the Android side hands to the shared frame (region C/D).
pub(crate) struct FrameInputs {
    /// Gesture detected from the touch drain (region B), if any.
    pub pending_gesture: Option<GestureEvent>,
    /// True while a quick-share or web-portal modal is open.
    pub modal_open: bool,
    /// Pending web-portal pairing request, if any.
    pub pending_pair: Option<PendingPair>,
    /// Pending quick-share transfer, if any.
    pub pending_quickshare: Option<PendingQuickShare>,
    /// Live quick-share conversion status, if any.
    pub quickshare_converting: Option<ConversionStatus>,
    /// Seconds since the previous frame tick.
    pub dt: f32,
}

impl FrameState {
    /// Region C: update slide/carousel state and draw one frame into `gfx`.
    ///
    /// `carousel_offset` is `Some` while a card-swipe animation is active.
    /// Returns the UI action requested during the egui pass, if any.
    pub fn draw_frame(
        &mut self,
        gfx: &mut Gfx,
        config_dir: &PathBuf,
        net_snap: &NetSnapshot,
        inputs: &FrameInputs,
        carousel_offset: Option<f32>,
    ) -> Option<UiAction> {
        let (Some(renderer), Some(painter)) = (gfx.slide_renderer.as_ref(), gfx.egui_painter.as_mut())
        else {
            return None;
        };
        let width = gfx.width;
        let height = gfx.height;
        let ppp = crate::pointer::effective_ui_scale(width, height, self.cfg.ui_scale);

        // Seamless release frame: on the frame `PointerPhase::Up` fires, `hold.live_drag_dx()`
        // has just cleared and `swipe_anim` is created after the UI pass below. Preserve the
        // release `dx` for this frame so the photo NEVER snaps back to 0px for 1 frame!
        let render_offset_px = effective_carousel_offset_px(
            carousel_offset,
            self.swipe_anim.is_some(),
            inputs.pending_gesture,
            ppp,
        );

        if let Some(offset_px) = render_offset_px {
            renderer.draw_carousel(
                width,
                height,
                self.prev_slide.as_ref(),
                self.current.as_ref(),
                self.next_slide.as_ref(),
                offset_px,
                self.cfg.slide_secs + self.cfg.transition_secs,
                self.cfg.fit_mode,
                self.cfg.blurred_fill,
                self.pinch_fit_active,
            );
        } else {
            let fade_alpha = if self.outgoing.is_some() {
                (self.fade_elapsed / self.cfg.transition_secs.max(0.1)).clamp(0.0, 1.0)
            } else {
                1.0
            };
            renderer.draw(
                width,
                height,
                self.outgoing.as_ref(),
                self.motion_slide.as_ref().or(self.current.as_ref()),
                fade_alpha,
                self.cfg.slide_secs + self.cfg.transition_secs,
                self.cfg.fit_mode,
                self.cfg.blurred_fill,
                self.pinch_fit_active,
            );
        }

        // Composite the 1.5x background-inverting clock over the photo when
        // the Invert style is selected.
        let show_clock = self.overlay_mode == crate::ui::OverlayMode::Hidden
            && !inputs.modal_open
            && (self.cfg.display_mode == DisplayMode::PhotoAndTime
                || (self.cfg.display_mode == DisplayMode::Widgets && self.cfg.widgets.clock));
        let default_clock_y = if self.cfg.display_mode == DisplayMode::Widgets
            && self.cfg.widgets.top_bar
        {
            108.0
        } else {
            32.0
        };
        let (clock_x, clock_y) = self
            .cfg
            .widget_positions
            .get("clock")
            .map(|p| (p[0], p[1]))
            .unwrap_or((LEFT_MARGIN, default_clock_y));
        if show_clock && self.cfg.clock_style == crate::config::ClockStyle::Invert
            && let Some(cp) = gfx.clock_painter.as_mut() {
                let clock_input = egui::RawInput {
                    time: Some(self.start_time.elapsed().as_secs_f64()),
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::pos2(0.0, 0.0),
                        egui::vec2(CLOCK_FBO_W as f32, CLOCK_FBO_H as f32),
                    )),
                    ..Default::default()
                };
                let clock_out = self.clock_ctx.run(clock_input, |ctx| {
                    draw_inverted_clock(
                        ctx,
                        self.cfg.tz_offset_hours,
                        self.cfg.clock_24h,
                        net_snap,
                    );
                });
                let clock_prims = self.clock_ctx.tessellate(clock_out.shapes, 1.0);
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

        // Expire the translucent HUD toast (2.6s total: 2.0s hold + 0.6s fade-out).
        if self
            .hud_toast
            .as_ref()
            .is_some_and(|(_, t)| t.elapsed() >= Duration::from_millis(2600))
        {
            self.hud_toast = None;
        }

        // Render the standard egui overlay (widgets, pause HUD, menu, settings).
        let need_ui = self.cfg.display_mode == DisplayMode::Widgets
            || self.cfg.display_mode == DisplayMode::PhotoAndTime
            || inputs.modal_open
            || inputs.quickshare_converting.is_some()
            || self.hud_toast.is_some()
            || self.overlay_mode != crate::ui::OverlayMode::Hidden
            || self.hold.progress() > 0.0
            || self.queue.is_empty();

        let mut ui_action = UiAction::None;
        let mut widget_action = WidgetAction::None;
        let mut pointer_over_widget = false;

        if need_ui {
            self.raw_input.time = Some(self.start_time.elapsed().as_secs_f64());
            // One-time diagnostic (web): the layout sees width/height/ppp.
            #[cfg(target_arch = "wasm32")]
            if !DIAG_LOGGED.load(std::sync::atomic::Ordering::Relaxed) {
                DIAG_LOGGED.store(true, std::sync::atomic::Ordering::Relaxed);
                web_sys::console::error_1(
                    &format!("pf: layout width={width} height={height} ppp={ppp:.3}").into(),
                );
            }
            self.raw_input.screen_rect = Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(width as f32 / ppp, height as f32 / ppp),
            ));
            let curr_name = self
                .current
                .as_ref()
                .map(|s| s.name.as_str())
                .unwrap_or("Loading...");
            let curr_date = self.current.as_ref().and_then(|s| s.taken_date);
            let curr_camera = self.current.as_ref().and_then(|s| s.camera_model.as_deref());
            let radio_snap = self.radio.status();
            let weather_loc = net_snap
                .weather
                .as_ref()
                .map(|w| w.location_name.as_str())
                .unwrap_or("");
            let local_ip_str = crate::mdns::local_ipv4()
                .map(|ip| ip.to_string())
                .unwrap_or_else(|| "Not connected".to_owned());
            let gdrive_status = self.gdrive.status();
            self.web_server
                .update_gdrive(&self.cfg.gdrive_urls, gdrive_status.clone());
            let status = StatusSnapshot {
                current_name: curr_name,
                photo_count: self.queue.len(),
                paused: self.paused,
                weather_location: weather_loc,
                local_ip: &local_ip_str,
                last_error: self.last_error.as_deref(),
                gdrive_status: &gdrive_status,
            };
            let web_url_opt = if self.cfg.web_server_enabled {
                crate::mdns::local_ipv4().map(|ip| format!("http://{ip}:{}", self.cfg.web_port))
            } else {
                None
            };

            let _inputs_modal = inputs.modal_open;
            let pending_pair = inputs.pending_pair.as_ref();
            let pending_quickshare = inputs.pending_quickshare.as_ref();
            let quickshare_converting = inputs.quickshare_converting.as_ref();
            let dt = inputs.dt;

            self.egui_ctx.set_pixels_per_point(ppp);
            let full_output = self.egui_ctx.run(self.raw_input.take(), |ctx| {
                if show_clock && self.cfg.clock_style != crate::config::ClockStyle::Invert {
                    draw_styled_clock(
                        ctx,
                        egui::pos2(clock_x, clock_y),
                        self.cfg.tz_offset_hours,
                        self.cfg.clock_24h,
                        self.cfg.clock_shadow,
                        self.cfg.clock_style,
                        net_snap,
                    );
                }
                if self.overlay_mode == crate::ui::OverlayMode::Hidden
                    && (self.cfg.display_mode == DisplayMode::Widgets
                        || self.cfg.display_mode == DisplayMode::PhotoAndTime
                        || pending_pair.is_some()
                        || pending_quickshare.is_some()
                        || quickshare_converting.is_some())
                {
                    widget_action = self.widget_state.draw(
                        ctx,
                        dt,
                        self.cfg.display_mode,
                        &self.cfg.widgets,
                        self.cfg.tz_offset_hours,
                        net_snap,
                        &radio_snap,
                        curr_name,
                        curr_date,
                        curr_camera,
                        self.queue.len(),
                        self.paused,
                        &self.cfg.tv_ip,
                        &mut self.cfg.widget_positions,
                        web_url_opt.as_deref(),
                        pending_pair,
                        pending_quickshare,
                        quickshare_converting,
                    );
                }
                if self.overlay_mode == crate::ui::OverlayMode::Hidden
                    && let Some((ref label, started)) = self.hud_toast {
                        let secs = started.elapsed().as_secs_f32();
                        let frac = if secs <= 2.0 {
                            1.0
                        } else {
                            (1.0 - (secs - 2.0) / 0.6).clamp(0.0, 1.0)
                        };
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
                if self.pinch_fit_active
                    && self.overlay_mode == crate::ui::OverlayMode::Hidden
                    && !inputs.modal_open
                {
                    egui::Area::new(egui::Id::new("pinch_fit_pill"))
                        .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -24.0))
                        .constrain(false)
                        .interactable(false)
                        .show(ctx, |ui| {
                            egui::Frame::none()
                                .fill(egui::Color32::from_rgba_unmultiplied(10, 15, 25, 165))
                                .rounding(egui::Rounding::same(18.0))
                                .inner_margin(egui::Margin::symmetric(20.0, 8.0))
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(format!(
                                                "{}  Fit to frame · Tap to resume",
                                                icons::PAUSE
                                            ))
                                            .size(20.0)
                                            .color(egui::Color32::from_rgba_unmultiplied(
                                                235, 240, 250, 230,
                                            )),
                                        )
                                        .wrap_mode(egui::TextWrapMode::Extend),
                                    );
                                });
                        });
                }
                ui_action = draw_overlay(
                    ctx,
                    &mut self.overlay_mode,
                    &mut self.draft_cfg,
                    &self.cfg,
                    &mut self.ui_state,
                    &self.hold,
                    &status,
                );
                pointer_over_widget = ctx.is_pointer_over_area();
            });
            // Tessellate using `full_output.pixels_per_point` so font-atlas glyph
            // quads (rasterized at `ppp`) map back to 1x logical points before the
            // painter projects points -> physical pixels via `ppp`.
            let primitives = self
                .egui_ctx
                .tessellate(full_output.shapes, full_output.pixels_per_point);
            for (id, delta) in &full_output.textures_delta.set {
                painter.set_texture(*id, delta);
            }
            painter.paint_primitives(
                [width as u32, height as u32],
                full_output.pixels_per_point,
                &primitives,
            );
            for id in &full_output.textures_delta.free {
                painter.free_texture(*id);
            }
        } else {
            self.raw_input.events.clear();
        }

        // Apply Night Mode warm color gamut shift & scheduled night auto-dimming.
        {
            use chrono::{DateTime, FixedOffset, Timelike};
            let unix_secs = net_snap.ntp.now_unix_secs();
            let offset = FixedOffset::east_opt(self.cfg.tz_offset_hours * 3600)
                .unwrap_or_else(|| FixedOffset::west_opt(6 * 3600).unwrap());
            let local_hour = DateTime::from_timestamp(unix_secs, 0)
                .unwrap_or_default()
                .with_timezone(&offset)
                .hour() as u8;
            // Preview live from draft_cfg while Settings modal is open.
            let in_settings = self.overlay_mode == crate::ui::OverlayMode::Config;
            let active_cfg = if in_settings {
                &self.draft_cfg
            } else {
                &self.cfg
            };
            let in_night = crate::config::is_night_window(
                local_hour,
                active_cfg.night_start_hour,
                active_cfg.night_end_hour,
            );
            let want_night_filter = match active_cfg.night_mode {
                crate::config::NightMode::Off => false,
                crate::config::NightMode::Auto => in_night,
                crate::config::NightMode::AlwaysOn => true,
            };
            let target_strength = if want_night_filter { 1.0_f32 } else { 0.0_f32 };
            let step = (inputs.dt * 0.9).min(1.0);
            if self.night_filter_strength < target_strength {
                self.night_filter_strength = (self.night_filter_strength + step).min(target_strength);
            } else if self.night_filter_strength > target_strength {
                self.night_filter_strength = (self.night_filter_strength - step).max(target_strength);
            }
            if let Some(renderer) = gfx.slide_renderer.as_ref() {
                renderer.apply_night_filter(width, height, self.night_filter_strength);
            }

            if !in_settings {
                let target_bri = if self.cfg.night_dim_enabled && in_night {
                    self.cfg.night_brightness
                } else {
                    self.cfg.brightness
                };
                if self.last_applied_brightness != Some(target_bri) {
                    self.last_applied_brightness = Some(target_bri);
                    set_screen_brightness_async(target_bri);
                }
            }
        }

        // Region D: translate widget clicks and gestures into UI actions.
        if ui_action == UiAction::None {
            match widget_action {
                WidgetAction::None => {}
                WidgetAction::OpenConfig => {
                    self.draft_cfg = self.cfg.clone();
                    self.overlay_mode = crate::ui::OverlayMode::Config;
                }
                WidgetAction::OpenMenu => {
                    self.overlay_mode = crate::ui::OverlayMode::Menu;
                }
                WidgetAction::TogglePhotoOnly => {
                    let next_mode = if self.cfg.display_mode == DisplayMode::PhotoOnly {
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
                    self.radio.toggle();
                }
                WidgetAction::RadioPrev => {
                    self.radio.prev_station();
                }
                WidgetAction::RadioNext => {
                    self.radio.next_station();
                }
                WidgetAction::RadioSelect(idx) => {
                    self.radio.select_station(idx);
                }
                WidgetAction::RadioVolUp => {
                    self.radio.volume_up();
                }
                WidgetAction::RadioVolDown => {
                    self.radio.volume_down();
                }
                WidgetAction::WidgetMoved => {
                    self.cfg.save(config_dir);
                }
                WidgetAction::DisableWidget(ref key) => {
                    if key.starts_with("doc_") {
                        if self.widget_state.remove_shared_doc(key) {
                            self.cfg.widget_positions.remove(key);
                            self.draft_cfg = self.cfg.clone();
                            self.cfg.save(config_dir);
                            self.hud_toast = Some(("Document deleted".to_owned(), Instant::now()));
                        }
                    } else {
                        let disabled = match key.as_str() {
                        "clock" => {
                            self.cfg.widgets.clock = false;
                            true
                        }
                        "weather" => {
                            self.cfg.widgets.weather_widget = false;
                            true
                        }
                        "lens" => {
                            self.cfg.widgets.photo_card = false;
                            true
                        }
                        "radio" => {
                            self.cfg.widgets.radio_widget = false;
                            true
                        }
                        "timer" => {
                            self.cfg.widgets.timer_widget = false;
                            true
                        }
                        "alarm" => {
                            self.cfg.widgets.alarm_widget = false;
                            true
                        }
                        "goes_east" => {
                            self.cfg.widgets.goes_east = false;
                            true
                        }
                        "himawari8" => {
                            self.cfg.widgets.himawari8 = false;
                            true
                        }
                        "calculator" => {
                            self.cfg.widgets.calculator = false;
                            true
                        }
                        "tv_remote" => {
                            self.cfg.widgets.tv_remote = false;
                            true
                        }
                        "system" => {
                            self.cfg.widgets.system_widget = false;
                            true
                        }
                        "moon" => {
                            self.cfg.widgets.moon_widget = false;
                            true
                        }
                        "upcoming" => {
                            self.cfg.widgets.upcoming = false;
                            true
                        }
                        _ => false,
                    };
                    if disabled {
                        self.cfg.widget_positions.remove(key);
                        self.draft_cfg = self.cfg.clone();
                        self.cfg.save(config_dir);
                        self.hud_toast = Some((
                            "Widget disabled (re-enable in Settings)".to_owned(),
                            Instant::now(),
                        ));
                    }
                    }
                }
                WidgetAction::DenyPair => {
                    self.web_server.clear_pending_pair();
                }
                WidgetAction::AcceptQuickShare(ref id) => {
                    self.quickshare.respond(id.clone(), true);
                }
                WidgetAction::RejectQuickShare(ref id) => {
                    self.quickshare.respond(id.clone(), false);
                }
            }
        }

        let stride_px = width.max(1) as f32 + CARD_GAP_PX;
        if ui_action == UiAction::None && widget_action == WidgetAction::None
            && let Some(gev) = inputs.pending_gesture {
                match gev {
                    GestureEvent::SwipeLeft(dx) => {
                        crate::alog("Gesture: SwipeLeft -> Card Next");
                        self.pinch_fit_active = false;
                        if self.next_slide.is_some() {
                            self.swipe_anim = Some(crate::frame_state::SwipeAnim {
                                start_px: dx * ppp,
                                target_px: -stride_px,
                                elapsed: 0.0,
                                duration: SWIPE_ANIM_SECS,
                                commit: crate::frame_state::SwipeCommit::Next,
                            });
                        } else {
                            ui_action = UiAction::NextPhoto;
                        }
                    }
                    GestureEvent::SwipeRight(dx) => {
                        crate::alog("Gesture: SwipeRight -> Card Prev");
                        self.pinch_fit_active = false;
                        if self.prev_slide.is_some() {
                            self.swipe_anim = Some(crate::frame_state::SwipeAnim {
                                start_px: dx * ppp,
                                target_px: stride_px,
                                elapsed: 0.0,
                                duration: SWIPE_ANIM_SECS,
                                commit: crate::frame_state::SwipeCommit::Prev,
                            });
                        } else {
                            ui_action = UiAction::PrevPhoto;
                        }
                    }
                    GestureEvent::SwipeSpringBack(dx) => {
                        self.swipe_anim = Some(crate::frame_state::SwipeAnim {
                            start_px: dx * ppp,
                            target_px: 0.0,
                            elapsed: 0.0,
                            duration: 0.18,
                            commit: crate::frame_state::SwipeCommit::None,
                        });
                    }
                    GestureEvent::Tap if !pointer_over_widget => {
                        if self.pinch_fit_active {
                            self.pinch_fit_active = false;
                            self.paused = false;
                            self.hud_toast =
                                Some((format!("{}  Playing", icons::PLAY), Instant::now()));
                        } else {
                            self.paused = !self.paused;
                            let lbl = if self.paused {
                                format!("{}  Paused", icons::PAUSE)
                            } else {
                                format!("{}  Playing", icons::PLAY)
                            };
                            self.hud_toast = Some((lbl, Instant::now()));
                        }
                    }
                    GestureEvent::Tap => {}
                }
            }

        Some(ui_action)
    }

    /// Region D (tail): handle the UI action requested this frame and advance
    /// the slide carousel state. Returns `false` if the app should quit.
    pub fn after_frame(
        &mut self,
        gfx: &mut Gfx,
        config_dir: &PathBuf,
        ui_action: UiAction,
    ) -> bool {
        match ui_action {
            UiAction::None | UiAction::Resume => {}
            UiAction::TogglePause => {
                self.paused = !self.paused;
                if !self.paused {
                    self.pinch_fit_active = false;
                }
            }
            UiAction::SetDisplayMode(dm) => {
                self.cfg.display_mode = dm;
                self.cfg.save(config_dir);
            }
            UiAction::SetBrightness(val) => {
                self.cfg.brightness = val;
                self.last_applied_brightness = Some(val);
                set_screen_brightness_async(val);
            }
            UiAction::SetUiScale(val) => {
                self.cfg.ui_scale =
                    val.clamp(crate::config::MIN_UI_SCALE, crate::config::MAX_UI_SCALE);
                self.cfg.save(config_dir);
            }
            UiAction::LookupZip(zip) => {
                self.cfg.weather_zip = zip.clone();
                self.net_services
                    .lookup_zip_async(zip, std::sync::Arc::clone(&self.zip_result_slot));
            }
            UiAction::ApplyBootTheme(theme) => {
                let device_name = format!("PictureFrame_{}", theme.label());
                self.cfg.boot_theme = theme;
                self.draft_cfg.boot_theme = theme;
                self.cfg.quickshare_name = device_name.clone();
                self.draft_cfg.quickshare_name = device_name;
                self.cfg.save(config_dir);
                self.mdns.set_slug(self.cfg.mdns_slug());
                self.quickshare.update(
                    self.cfg.quickshare_enabled,
                    self.cfg.quickshare_auto_accept,
                    &self.cfg.quickshare_name,
                    &self.cfg.photo_dir,
                );
                apply_boot_theme_async(theme);
                self.hud_toast = Some((
                    format!(
                        "{}  Family: {} (reboot for boot logo)",
                        icons::THEME,
                        theme.label()
                    ),
                    Instant::now(),
                ));
            }
            UiAction::SetAdbDebug(enabled) => {
                self.cfg.adb_debug_enabled = enabled;
                self.cfg.save(config_dir);
                self.mdns.set_enabled(enabled);
                set_adb_debug_async(enabled);
            }
            UiAction::SetWebServer(enabled, password) => {
                self.cfg.web_server_enabled = enabled;
                self.cfg.web_password = password;
                self.cfg.save(config_dir);
                self.web_server.update(
                    self.cfg.web_server_enabled,
                    &self.cfg.photo_dir,
                    &self.cfg.web_password,
                    &self.cfg.authorized_users,
                );
            }
            UiAction::RevokeUser(tok) => {
                self.cfg.authorized_users.retain(|u| u.token != tok);
                self.draft_cfg.authorized_users = self.cfg.authorized_users.clone();
                self.cfg.save(config_dir);
                self.web_server.update(
                    self.cfg.web_server_enabled,
                    &self.cfg.photo_dir,
                    &self.cfg.web_password,
                    &self.cfg.authorized_users,
                );
            }
            UiAction::SetQuickShare(enabled, auto_accept) => {
                self.cfg.quickshare_enabled = enabled;
                self.cfg.quickshare_auto_accept = auto_accept;
                self.cfg.save(config_dir);
                self.mdns.set_slug(self.cfg.mdns_slug());
                self.quickshare.update(
                    self.cfg.quickshare_enabled,
                    self.cfg.quickshare_auto_accept,
                    &self.cfg.quickshare_name,
                    &self.cfg.photo_dir,
                );
            }
            UiAction::AddGDriveUrl(url) => {
                let clean = url.trim().to_owned();
                if !clean.is_empty() && !self.cfg.gdrive_urls.iter().any(|u| u.trim() == clean) {
                    self.cfg.gdrive_urls.push(clean);
                    self.draft_cfg.gdrive_urls = self.cfg.gdrive_urls.clone();
                    self.cfg.save(config_dir);
                    self.gdrive.update(&self.cfg.gdrive_urls, &self.cfg.photo_dir);
                    self.gdrive.trigger_now();
                }
            }
            UiAction::RemoveGDriveUrl(idx) => {
                if idx < self.cfg.gdrive_urls.len() {
                    self.cfg.gdrive_urls.remove(idx);
                    self.draft_cfg.gdrive_urls = self.cfg.gdrive_urls.clone();
                    self.cfg.save(config_dir);
                    self.gdrive.update(&self.cfg.gdrive_urls, &self.cfg.photo_dir);
                }
            }
            UiAction::TestGDriveSync => {
                self.gdrive.update(&self.cfg.gdrive_urls, &self.cfg.photo_dir);
                self.gdrive.trigger_now();
            }
            UiAction::ResetWidgetLayout => {
                self.cfg.widget_positions.clear();
                self.draft_cfg.widget_positions.clear();
                self.cfg.save(config_dir);
            }
            UiAction::HideCurrentPhoto => {
                if let Some(slide) = self.current.take() {
                    let name = slide.name.clone();
                    if let Some(g) = gfx.gl.as_ref() {
                        slide.destroy(g);
                    }
                    if !self.cfg.hidden_photos.iter().any(|h| h == &name) {
                        self.cfg.hidden_photos.push(name.clone());
                        self.cfg.save(config_dir);
                    }
                    self.queue.remove_by_name(&name);
                    crate::alog(&format!("Hidden photo from rotation: {name}"));
                }
                if let Some(g) = gfx.gl.as_ref() {
                    if let Some(old) = self.outgoing.take() {
                        old.destroy(g);
                    }
                    if let Some(old) = self.prev_slide.take() {
                        old.destroy(g);
                    }
                }
                self.current = self.next_slide.take();
                self.pending_curr = None;
                self.pending_next = None;
                self.pending_prev = None;
            }
            UiAction::DeleteCurrentPhoto => {
                if let Some(slide) = self.current.take() {
                    let name = slide.name.clone();
                    if let Some(g) = gfx.gl.as_ref() {
                        slide.destroy(g);
                    }
                    let ok = self.queue.delete_by_name(&name);
                    crate::alog(&format!("Deleted photo from storage ({ok}): {name}"));
                }
                if let Some(g) = gfx.gl.as_ref() {
                    if let Some(old) = self.outgoing.take() {
                        old.destroy(g);
                    }
                    if let Some(old) = self.prev_slide.take() {
                        old.destroy(g);
                    }
                }
                self.current = self.next_slide.take();
                self.pending_curr = None;
                self.pending_next = None;
                self.pending_prev = None;
            }
            UiAction::RestoreHidden => {
                self.cfg.hidden_photos.clear();
                self.draft_cfg.hidden_photos.clear();
                self.cfg.save(config_dir);
                if let Some(g) = gfx.gl.as_ref() {
                    if let Some(s) = self.prev_slide.take() {
                        s.destroy(g);
                    }
                    if let Some(s) = self.next_slide.take() {
                        s.destroy(g);
                    }
                }
                self.pending_next = None;
                self.pending_prev = None;
                self.queue
                    .rescan(&self.cfg.photo_dir, self.cfg.order, &self.cfg.hidden_photos);
            }
            UiAction::NextPhoto => {
                crate::alog("UiAction::NextPhoto");
                let stride_px = gfx.width.max(1) as f32 + CARD_GAP_PX;
                if self.next_slide.is_some() {
                    self.swipe_anim = Some(crate::frame_state::SwipeAnim {
                        start_px: 0.0,
                        target_px: -stride_px,
                        elapsed: 0.0,
                        duration: SWIPE_ANIM_SECS,
                        commit: crate::frame_state::SwipeCommit::Next,
                    });
                } else if self.queue.len() > 1 {
                    if let Some(g) = gfx.gl.as_ref() {
                        if let Some(s) = self.outgoing.take() {
                            s.destroy(g);
                        }
                        if let Some(s) = self.prev_slide.take() {
                            s.destroy(g);
                        }
                    }
                    self.pending_curr = None;
                    self.pending_next = None;
                    self.pending_prev = None;
                    self.need_curr_reload = true;
                    self.queue.advance_index();
                }
            }
            UiAction::PrevPhoto => {
                crate::alog("UiAction::PrevPhoto");
                let stride_px = gfx.width.max(1) as f32 + CARD_GAP_PX;
                if self.prev_slide.is_some() {
                    self.swipe_anim = Some(crate::frame_state::SwipeAnim {
                        start_px: 0.0,
                        target_px: stride_px,
                        elapsed: 0.0,
                        duration: SWIPE_ANIM_SECS,
                        commit: crate::frame_state::SwipeCommit::Prev,
                    });
                } else if self.queue.len() > 1 {
                    if let Some(g) = gfx.gl.as_ref() {
                        if let Some(s) = self.outgoing.take() {
                            s.destroy(g);
                        }
                        if let Some(s) = self.prev_slide.take() {
                            s.destroy(g);
                        }
                    }
                    self.pending_curr = None;
                    self.pending_next = None;
                    self.pending_prev = None;
                    self.need_curr_reload = true;
                    self.queue.retreat_index();
                }
            }
            UiAction::ApplyConfig(new_cfg) => {
                let need_rescan =
                    new_cfg.photo_dir != self.cfg.photo_dir || new_cfg.order != self.cfg.order;
                let rot_changed = new_cfg.screen_rotation != self.cfg.screen_rotation;
                self.net_services
                    .set_coords(new_cfg.weather_lat, new_cfg.weather_lon);
                self.cfg = new_cfg;
                self.cfg.save(config_dir);
                self.last_applied_brightness = None;
                if rot_changed {
                    set_screen_rotation_async(self.cfg.screen_rotation);
                }
                self.web_server.update(
                    self.cfg.web_server_enabled,
                    &self.cfg.photo_dir,
                    &self.cfg.web_password,
                    &self.cfg.authorized_users,
                );
                self.mdns.set_slug(self.cfg.mdns_slug());
                self.quickshare.update(
                    self.cfg.quickshare_enabled,
                    self.cfg.quickshare_auto_accept,
                    &self.cfg.quickshare_name,
                    &self.cfg.photo_dir,
                );
                self.gdrive.update(&self.cfg.gdrive_urls, &self.cfg.photo_dir);
                if need_rescan {
                    if let Some(g) = gfx.gl.as_ref() {
                        if let Some(s) = self.prev_slide.take() {
                            s.destroy(g);
                        }
                        if let Some(s) = self.current.take() {
                            s.destroy(g);
                        }
                        if let Some(s) = self.next_slide.take() {
                            s.destroy(g);
                        }
                        if let Some(s) = self.outgoing.take() {
                            s.destroy(g);
                        }
                    }
                    self.pending_prev = None;
                    self.pending_curr = None;
                    self.pending_next = None;
                    self.widget_state.set_photo_dir(&self.cfg.photo_dir);
                    self.queue
                        .rescan(&self.cfg.photo_dir, self.cfg.order, &self.cfg.hidden_photos);
                }
            }
            UiAction::Rescan => {
                if let Some(g) = gfx.gl.as_ref() {
                    if let Some(s) = self.prev_slide.take() {
                        s.destroy(g);
                    }
                    if let Some(s) = self.current.take() {
                        s.destroy(g);
                    }
                    if let Some(s) = self.next_slide.take() {
                        s.destroy(g);
                    }
                    if let Some(s) = self.outgoing.take() {
                        s.destroy(g);
                    }
                }
                self.pending_prev = None;
                self.pending_curr = None;
                self.pending_next = None;
                self.queue
                    .rescan(&self.cfg.photo_dir, self.cfg.order, &self.cfg.hidden_photos);
            }
            UiAction::Quit => {
                self.radio.stop();
                self.alarm_ringer.stop();
                self.cfg.save(config_dir);
                return false;
            }
        }
        true
    }
}

/// Duration of the card-swipe settle animation in seconds.
const SWIPE_ANIM_SECS: f32 = 0.24;

/// Android-only helpers are cfg'd no-ops off Android so the shared loop
/// compiles on Linux and web.
#[cfg(target_os = "android")]
fn set_screen_brightness_async(val: u8) {
    crate::set_screen_brightness_async(val);
}
#[cfg(not(target_os = "android"))]
fn set_screen_brightness_async(_val: u8) {}

#[cfg(target_os = "android")]
fn set_screen_rotation_async(rot: crate::config::ScreenRotation) {
    crate::set_screen_rotation_async(rot);
}
#[cfg(not(target_os = "android"))]
fn set_screen_rotation_async(_rot: crate::config::ScreenRotation) {}

#[cfg(target_os = "android")]
fn apply_boot_theme_async(theme: crate::config::BootTheme) {
    crate::apply_boot_theme_async(theme);
}
#[cfg(not(target_os = "android"))]
fn apply_boot_theme_async(_theme: crate::config::BootTheme) {}

#[cfg(target_os = "android")]
fn set_adb_debug_async(enabled: bool) {
    crate::set_adb_debug_async(enabled);
}
#[cfg(not(target_os = "android"))]
fn set_adb_debug_async(_enabled: bool) {}

/// Computes the physical-pixel carousel offset for `draw_carousel`, preserving
/// the release `dx` on the exact frame a swipe gesture is emitted so the card
/// never snaps back to `0px` for one frame before `SwipeAnim` begins.
fn effective_carousel_offset_px(
    carousel_offset: Option<f32>,
    has_swipe_anim: bool,
    pending_gesture: Option<GestureEvent>,
    ppp: f32,
) -> Option<f32> {
    if let Some(off) = carousel_offset {
        return Some(if has_swipe_anim { off } else { off * ppp });
    }
    match pending_gesture {
        Some(
            GestureEvent::SwipeLeft(dx)
            | GestureEvent::SwipeRight(dx)
            | GestureEvent::SwipeSpringBack(dx),
        ) => Some(dx * ppp),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_frame_preserves_swipe_offset_without_snap_back() {
        // On PointerPhase::Up, live_drag_dx() is None and swipe_anim is not yet set,
        // so pending_gesture must supply the physical offset for that frame.
        assert_eq!(
            effective_carousel_offset_px(None, false, Some(GestureEvent::SwipeLeft(-320.0)), 1.0),
            Some(-320.0)
        );
        assert_eq!(
            effective_carousel_offset_px(None, false, Some(GestureEvent::SwipeRight(240.0)), 2.0),
            Some(480.0)
        );
        assert_eq!(
            effective_carousel_offset_px(
                None,
                false,
                Some(GestureEvent::SwipeSpringBack(-80.0)),
                1.0
            ),
            Some(-80.0)
        );
        assert_eq!(
            effective_carousel_offset_px(None, false, Some(GestureEvent::Tap), 1.0),
            None
        );
        // Active live drag scales by ppp; active SwipeAnim is already in physical pixels.
        assert_eq!(
            effective_carousel_offset_px(Some(-150.0), false, None, 2.0),
            Some(-300.0)
        );
        assert_eq!(
            effective_carousel_offset_px(Some(-600.0), true, None, 2.0),
            Some(-600.0)
        );
    }
}