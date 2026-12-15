//! Platform-neutral per-frame logic shared by every entry point.
//!
//! The block that used to live between the Android touch drain and the
//! EGL draw in `android_main`: hold-detector menu trigger, web portal and
//! quick-share event polling, zip lookup slot, background decode collection,
//! GL texture upload of pending slides, slot pre-decode requests, swipe
//! animation advance, and Ken Burns / auto-slideshow timers. Mentions only
//! `self` (FrameState), `gfx` (Gfx), `config_dir`, `surface_ready`, `dt` and
//! `modal_open`; no `egl`, `AndroidApp`, `MainEvent` or `InputEvent`.

use std::path::PathBuf;
use crate::time::Instant;

use crate::gfx::Gfx;
use crate::renderer::Slide;
use crate::photos::DecodeSlot;
use crate::ui::OverlayMode;
use crate::alog;

use crate::frame_state::{FrameState, SwipeCommit};
use crate::{quickshare, webserver};

impl FrameState {
    /// Runs the platform-neutral per-frame logic.
    ///
    /// `surface_ready` replaces the old `surface.is_some()` checks; returns
    /// the carousel offset (live drag or swipe animation) for the draw pass.
    pub fn pre_frame(
        &mut self,
        gfx: &mut Gfx,
        config_dir: &PathBuf,
        surface_ready: bool,
        dt: f32,
        modal_open: bool,
    ) -> Option<f32> {
        if self.overlay_mode == OverlayMode::Hidden
            && !modal_open
            && !self.widget_state.is_holding_or_dragging()
            && self.hold.poll_triggered()
        {
            self.overlay_mode = OverlayMode::Menu;
            self.hold.cancel();
        }

        // Poll events from the embedded LAN Web Portal (photo uploads, events, authorized users).
        while let Some(ev) = self.web_server.try_recv() {
            match ev {
                webserver::WebEvent::ShowPhoto(path) => {
                    alog(&format!("Web upload -> showing immediately: {}", path.display()));
                    self.queue.insert_and_select(path);
                    self.pending_curr = None;
                    self.pending_next = None;
                    self.pending_prev = None;
                    if surface_ready
                        && let Some(g) = gfx.gl.as_ref() {
                            if let Some(s) = self.next_slide.take() {
                                s.destroy(g);
                            }
                            if let Some(s) = self.prev_slide.take() {
                                s.destroy(g);
                            }
                        }
                    self.need_curr_reload = true;
                }
                webserver::WebEvent::UpdateEvents(items) => {
                    alog(&format!("Web portal updated calendar events ({} items)", items.len()));
                    self.widget_state.set_upcoming_events(items);
                }
                webserver::WebEvent::UsersChanged(users) => {
                    alog(&format!("Web portal authorized users updated ({})", users.len()));
                    self.cfg.authorized_users = users.clone();
                    self.draft_cfg.authorized_users = users;
                    self.cfg.save(config_dir);
                }
                webserver::WebEvent::AddGDriveUrl(url) => {
                    let clean = url.trim().to_owned();
                    if !clean.is_empty() && !self.cfg.gdrive_urls.iter().any(|u| u.trim() == clean) {
                        alog(&format!("Web portal added Google Drive URL: {clean}"));
                        self.cfg.gdrive_urls.push(clean);
                        self.draft_cfg.gdrive_urls = self.cfg.gdrive_urls.clone();
                        self.cfg.save(config_dir);
                        self.gdrive.update(&self.cfg.gdrive_urls, &self.cfg.photo_dir);
                        self.gdrive.trigger_now();
                    }
                }
                webserver::WebEvent::RemoveGDriveUrl(idx) => {
                    if idx < self.cfg.gdrive_urls.len() {
                        let removed = self.cfg.gdrive_urls.remove(idx);
                        alog(&format!("Web portal removed Google Drive URL: {removed}"));
                        self.draft_cfg.gdrive_urls = self.cfg.gdrive_urls.clone();
                        self.cfg.save(config_dir);
                        self.gdrive.update(&self.cfg.gdrive_urls, &self.cfg.photo_dir);
                    }
                }
                webserver::WebEvent::TriggerGDriveSync => {
                    self.gdrive.trigger_now();
                }
                webserver::WebEvent::ShowDocument(doc) => {
                    let title = doc.title.clone();
                    self.widget_state.add_and_open_doc(doc);
                    self.hud_toast = Some((format!("Opened {title}"), Instant::now()));
                }
                webserver::WebEvent::OpenYouTube(url) => {
                    alog(&format!("Web/iOS Share YouTube -> NewPipe: {url}"));
                    crate::docs::open_youtube_in_newpipe(&url);
                    self.hud_toast = Some(("Opening YouTube in NewPipe...".to_owned(), Instant::now()));
                }
            }
        }

        // Poll newly imported photos from the background Google Drive public folder sync.
        while let Some(ev) = self.gdrive.try_recv() {
            match ev {
                crate::gdrive::GDriveEvent::PhotoImported(path) => {
                    let fname = path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("photo")
                        .to_owned();
                    self.queue.append_if_new(path);
                    self.hud_toast = Some((
                        format!("Google Drive: imported {fname}"),
                        Instant::now(),
                    ));
                }
            }
        }

        // Poll events from the embedded Android Quick Share receiver.
        while let Some(ev) = self.quickshare.try_recv() {
            match ev {
                quickshare::QuickShareEvent::PhotoReceived { path, sender_name } => {
                    alog(&format!(
                        "Quick Share from {sender_name} -> showing immediately: {}",
                        path.display()
                    ));
                    self.queue.insert_and_select(path);
                    self.pending_curr = None;
                    self.pending_next = None;
                    self.pending_prev = None;
                    if surface_ready
                        && let Some(g) = gfx.gl.as_ref() {
                            if let Some(s) = self.outgoing.take() {
                                s.destroy(g);
                            }
                            if let Some(s) = self.next_slide.take() {
                                s.destroy(g);
                            }
                            if let Some(s) = self.prev_slide.take() {
                                s.destroy(g);
                            }
                        }
                    if let Some(s) = self.current.as_mut() {
                        s.elapsed = 0.0;
                    }
                    self.swipe_anim = None;
                    self.fade_elapsed = 0.0;
                    self.need_curr_reload = true;
                    let toast = if sender_name.is_empty() {
                        "Picture imported via Quick Share".to_owned()
                    } else {
                        format!("Picture from {sender_name} imported")
                    };
                    self.hud_toast = Some((toast, Instant::now()));
                }
                quickshare::QuickShareEvent::CalendarUpdated {
                    added,
                    events,
                    sender_name,
                } => {
                    alog(&format!(
                        "Quick Share from {sender_name} imported {added} calendar event(s)"
                    ));
                    let first_ev = events.first().cloned();
                    self.widget_state.set_upcoming_events(events);
                    if added > 0
                        && let Some(ev) = first_ev {
                            let snap = self.net_services.snapshot();
                            self.widget_state.open_calendar_to_event(
                                &ev.when,
                                Some(ev.title),
                                self.cfg.tz_offset_hours,
                                &snap,
                            );
                        }
                    let toast = if sender_name.is_empty() {
                        format!("Calendar +{added} event(s)")
                    } else {
                        format!("Calendar from {sender_name} (+{added})")
                    };
                    self.hud_toast = Some((toast, Instant::now()));
                }
                quickshare::QuickShareEvent::DocumentReceived { doc, sender_name } => {
                    let title = doc.title.clone();
                    self.widget_state.add_and_open_doc(doc);
                    let toast = if sender_name.is_empty() {
                        format!("Document received: {title}")
                    } else {
                        format!("{title} from {sender_name}")
                    };
                    self.hud_toast = Some((toast, Instant::now()));
                }
                quickshare::QuickShareEvent::OpenYouTube { url, sender_name } => {
                    alog(&format!("Quick Share from {sender_name} YouTube -> NewPipe: {url}"));
                    crate::docs::open_youtube_in_newpipe(&url);
                    let toast = if sender_name.is_empty() {
                        "Opening YouTube in NewPipe...".to_owned()
                    } else {
                        format!("Opening YouTube from {sender_name}...")
                    };
                    self.hud_toast = Some((toast, Instant::now()));
                }
            }
        }

        // Poll completed async ZIP lookup result.
        if let Ok(mut slot) = self.zip_result_slot.lock()
            && let Some(z) = slot.take() {
                self.ui_state.zip_status = z.label.clone();
                if z.ok {
                    self.cfg.weather_lat = z.lat;
                    self.cfg.weather_lon = z.lon;
                    self.cfg.tz_offset_hours = z.tz_offset;
                    self.draft_cfg.weather_lat = z.lat;
                    self.draft_cfg.weather_lon = z.lon;
                    self.draft_cfg.tz_offset_hours = z.tz_offset;
                    self.cfg.save(config_dir);
                }
            }

        // Collect completed background decodes into their respective slots.
        if let Some((slot, path, decoded_res)) = self.queue.try_recv() {
            match decoded_res {
                Ok(decoded) => {
                    self.last_error = None;
                    match slot {
                        DecodeSlot::Current => self.pending_curr = Some(decoded),
                        DecodeSlot::Next => self.pending_next = Some(decoded),
                        DecodeSlot::Prev => self.pending_prev = Some(decoded),
                    }
                }
                Err(err) => {
                    alog(&format!("Decode error ({slot:?}, evicting {}): {err}", path.display()));
                    self.last_error = Some(err);
                    // Evict the unreadable file from the queue so Current/Next/Prev never retry it in a tight loop.
                    self.queue.evict_path(&path);
                }
            }
        }

        // Upload any pending decoded photos to GL textures ONLY while EGL surface is bound.
        if surface_ready
            && let Some(g) = gfx.gl.as_ref() {
                if let Some(decoded) = self.pending_curr.take() {
                    match Slide::from_decoded(g, decoded, self.cfg.motion) {
                        Ok(s) => {
                            if let Some(old) = self.current.replace(s) {
                                old.destroy(g);
                            }
                            self.need_curr_reload = false;
                        }
                        Err(e) => alog(&format!("Texture upload (curr) error: {e:#}")),
                    }
                }
                if let Some(decoded) = self.pending_next.take() {
                    match Slide::from_decoded(g, decoded, self.cfg.motion) {
                        Ok(s) => {
                            if let Some(old) = self.next_slide.replace(s) {
                                old.destroy(g);
                            }
                        }
                        Err(e) => alog(&format!("Texture upload (next) error: {e:#}")),
                    }
                }
                if let Some(decoded) = self.pending_prev.take() {
                    match Slide::from_decoded(g, decoded, self.cfg.motion) {
                        Ok(s) => {
                            if let Some(old) = self.prev_slide.replace(s) {
                                old.destroy(g);
                            }
                        }
                        Err(e) => alog(&format!("Texture upload (prev) error: {e:#}")),
                    }
                }
            }

        // Auto-reshuffle DailyRandom at local midnight or HourlyRandom on the hour.
        let unix_secs = self.net_services.snapshot().ntp.now_unix_secs();
        if self
            .queue
            .refresh_time_bucket_if_needed(unix_secs as f64, self.cfg.tz_offset_hours)
        {
            self.pending_next = None;
            self.pending_prev = None;
            if surface_ready
                && let Some(g) = gfx.gl.as_ref()
            {
                if let Some(s) = self.next_slide.take() {
                    s.destroy(g);
                }
                if let Some(s) = self.prev_slide.take() {
                    s.destroy(g);
                }
            }
        }

        // Keep prev, self.current, and next slots continuously pre-decoded in the background.
        if !self.queue.is_decoding() && !self.queue.is_empty() {
            if (self.current.is_none() || self.need_curr_reload) && self.pending_curr.is_none() {
                self.queue.request_slot(DecodeSlot::Current);
            } else if self.queue.len() > 1 && self.next_slide.is_none() && self.pending_next.is_none() {
                self.queue.request_slot(DecodeSlot::Next);
            } else if self.queue.len() > 1 && self.prev_slide.is_none() && self.pending_prev.is_none() {
                self.queue.request_slot(DecodeSlot::Prev);
            }
        }

        // Advance active card-swipe animation (always animates, even while self.paused or in menu).
        let live_drag = self.hold.live_drag_dx();
        if live_drag.is_some() {
            self.swipe_anim = None;
            if let (Some(old), Some(g)) = (self.outgoing.take(), gfx.gl.as_ref())
                && surface_ready {
                    old.destroy(g);
                }
        } else if let Some(mut anim) = self.swipe_anim {
            anim.elapsed += dt;
            if anim.is_done() {
                self.swipe_anim = None;
                if surface_ready
                    && let Some(g) = gfx.gl.as_ref() {
                        match anim.commit {
                            SwipeCommit::Next => {
                                if let Some(old_out) = self.outgoing.take() {
                                    old_out.destroy(g);
                                }
                                if let Some(old_prev) = self.prev_slide.take() {
                                    old_prev.destroy(g);
                                }
                                if let Some(mut curr) = self.current.take() {
                                    curr.elapsed = 0.0;
                                    self.prev_slide = Some(curr);
                                }
                                self.current = self.next_slide.take();
                                if let Some(s) = self.current.as_mut() {
                                    s.elapsed = 0.0;
                                }
                                self.pending_next = None;
                                self.queue.advance_index();
                            }
                            SwipeCommit::Prev => {
                                if let Some(old_out) = self.outgoing.take() {
                                    old_out.destroy(g);
                                }
                                if let Some(old_next) = self.next_slide.take() {
                                    old_next.destroy(g);
                                }
                                if let Some(mut curr) = self.current.take() {
                                    curr.elapsed = 0.0;
                                    self.next_slide = Some(curr);
                                }
                                self.current = self.prev_slide.take();
                                if let Some(s) = self.current.as_mut() {
                                    s.elapsed = 0.0;
                                }
                                self.pending_prev = None;
                                self.queue.retreat_index();
                            }
                            SwipeCommit::None => {}
                        }
                    }
            } else {
                self.swipe_anim = Some(anim);
            }
        }

        let carousel_offset: Option<f32> = live_drag.or_else(|| self.swipe_anim.map(|a| a.current_offset()));

        // Drive embedded Samsung/Pixel Motion Photo clip playback for the active slide.
        let allow_motion = self.cfg.motion_photos_enabled
            && !self.paused
            && self.overlay_mode == OverlayMode::Hidden
            && surface_ready
            && carousel_offset.is_none()
            && self.current.is_some();
        if allow_motion {
            if let Some(curr_path) = self.queue.current_path() {
                self.motion_player.start_for_photo(curr_path);
            }
            if let Some(frame) = self.motion_player.take_frame()
                && let Some(g) = gfx.gl.as_ref()
            {
                if let Some(ms) = self.motion_slide.as_mut() {
                    ms.update_rgba(g, frame.width, frame.height, &frame.rgba);
                } else if let Ok(ms) = Slide::from_rgba(g, frame.width, frame.height, &frame.rgba) {
                    self.motion_slide = Some(ms);
                }
            }
            if !self.motion_player.is_playing()
                && let (Some(old), Some(g)) = (self.motion_slide.take(), gfx.gl.as_ref())
            {
                old.destroy(g);
            }
        } else {
            self.motion_player.stop();
            if surface_ready
                && let (Some(old), Some(g)) = (self.motion_slide.take(), gfx.gl.as_ref())
            {
                old.destroy(g);
            }
        }

        // Advance Ken Burns + auto-slideshow timers when not self.paused and not swiping.
        let effective_paused = self.paused
            || self.overlay_mode != OverlayMode::Hidden
            || !surface_ready
            || carousel_offset.is_some();
        if !effective_paused {
            if let Some(slide) = self.current.as_mut()
                && !self.motion_player.is_playing()
            {
                slide.elapsed += dt;
            }
            if let Some(prev) = self.outgoing.as_mut() {
                prev.elapsed += dt;
                self.fade_elapsed += dt;
                if self.fade_elapsed >= self.cfg.transition_secs
                    && let (Some(old), Some(g)) = (self.outgoing.take(), gfx.gl.as_ref()) {
                        old.destroy(g);
                    }
            }
            // Auto-advance via smooth move-fade when slide duration elapses.
            if self.outgoing.is_none()
                && self.next_slide.is_some()
                && self.current
                    .as_ref()
                    .is_some_and(|s| s.elapsed >= self.cfg.slide_secs)
                && let Some(g) = gfx.gl.as_ref() {
                    if let Some(old_prev) = self.prev_slide.take() {
                        old_prev.destroy(g);
                    }
                    self.outgoing = self.current.take();
                    self.current = self.next_slide.take();
                    if let Some(s) = self.current.as_mut() {
                        s.elapsed = 0.0;
                    }
                    self.fade_elapsed = 0.0;
                    self.pending_next = None;
                    self.pending_prev = None;
                    self.queue.advance_index();
                }
        }        carousel_offset
    }
}
